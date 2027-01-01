//! Wiki Store — NIP-54 (`kind 30818` articles, `kind 30819` redirects,
//! `kind 818` merge requests, `kind 10101` preferred wiki authors,
//! `kind 10102` wiki relays) + NKBIP-06 MIME tags + `#w` backlinks across
//! `30818` and `30041`.

use nostrblue_protocol::CompactSortExt;
use crate::stores::nostr_client::{self, FetchProfile, FetchTarget};
use crate::stores::relay;
use crate::stores::social::wot_store;
use crate::utils::nip54::{
    extract_asciidoc_heading_title, extract_wikilinks, normalize_wiki_dtag, parse_merge_request,
    parse_wiki_article, parse_wiki_redirect, rank_wiki_versions,
    wiki_backlinks_filter as build_backlinks_filter, wikilinks_to_tags, WikiArticle,
    WikiMergeRequest, WikiRedirect, WikiVersionRank, KIND_MERGE_REQUEST, KIND_WIKI_ARTICLE,
    KIND_WIKI_REDIRECT,
};
use crate::utils::nkbip06::{build_mime_filter_tag, CATEGORY_ARTICLE, USE_WIKI};
use crate::utils::parsing::asciidoc::{detect_content_format_for_event, ContentFormat};
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::time::Duration;

type StdResult<T, E> = std::result::Result<T, E>;

/// NIP-51 Kind 10101: Good Wiki Authors (user's preferred wiki authors list).
pub const KIND_WIKI_AUTHORS: u16 = 10101;
/// NIP-51 Kind 10102: Good Wiki Relays (user's preferred wiki relays list).
pub const KIND_WIKI_RELAYS: u16 = 10102;

const WIKI_CACHE_SIZE: usize = 300;
const BACKLINKS_CACHE_SIZE: usize = 150;
const REDIRECTS_CACHE_SIZE: usize = 500;
const MAX_REDIRECT_HOPS: usize = 5;
const MAX_WIKI_EXTRA_RELAY_HINTS: usize = 6;

/// Cached wiki page with parsed NIP-54 + NKBIP-06 metadata and relay provenance.
#[derive(Clone, Debug)]
pub struct CachedWikiPage {
    pub event: NostrEvent,
    pub article: WikiArticle,
    pub naddr: String,
    pub a_tag: String,
    pub forward_links: Vec<String>,
    pub backward_links: Vec<String>,
    /// Relay URLs where this event was observed (for provenance pills)
    pub seen_on: Vec<String>,
}

impl PartialEq for CachedWikiPage {
    fn eq(&self, other: &Self) -> bool {
        self.a_tag == other.a_tag && self.event.created_at == other.event.created_at
    }
}

/// A backlink referencing a wiki topic from either a `kind 30818` wiki page
/// or a `kind 30041` NKBIP-01 publication section.
#[derive(Clone, Debug, PartialEq)]
pub struct WikiBacklinkItem {
    pub event: NostrEvent,
    pub kind: u16,
    pub title: String,
    pub identifier: String,
    pub summary: Option<String>,
    pub author_pubkey: String,
    pub naddr: String,
}

/// Wiki page metadata for sidebar/list displays.
#[derive(Clone, Debug, PartialEq)]
pub struct WikiMetadata {
    pub identifier: String,
    pub title: String,
    pub summary: Option<String>,
    pub author_pubkey: String,
    pub created_at: u64,
    pub naddr: String,
}

/// A topic version ranked by NIP-54 trust/reaction/deference signals.
#[derive(Clone, Debug, PartialEq)]
pub struct RankedWikiVersion {
    pub page: CachedWikiPage,
    pub rank: WikiVersionRank,
    pub positive_votes: usize,
    pub negative_votes: usize,
    pub deferred_to_pubkey: Option<String>,
}

/// Result returned when publishing a wiki page so callers can immediately
/// navigate to the exact normalized slug without a cold-load race.
#[derive(Clone, Debug)]
pub struct PublishedWikiPage {
    pub npub: String,
    pub identifier: String,
}

/// Parameters for publishing or updating a NIP-54 wiki page (`kind 30818`).
#[derive(Clone, Debug, Default)]
pub struct WikiPublishParams {
    pub title: String,
    pub content: String,
    pub identifier: Option<String>,
    pub summary: Option<String>,
    pub topics: Vec<String>,
    pub format: Option<ContentFormat>,
    /// Optional fork reference `(a_tag, event_id, relay_hint)` for `fork` markers.
    pub fork_source: Option<(String, String, Option<String>)>,
    /// Optional deference target `(a_tag, event_id, relay_hint)` for `defer` markers.
    pub defer_target: Option<(String, String, Option<String>)>,
    /// Optional cross-cutting Nostr publish options (NIP-36/70/57).
    pub publish_options: Option<nostr_client::publish_options::PublishOptions>,
}

/// Wiki page cache (keyed by a_tag: `"30818:<pubkey>:<identifier>"`).
pub static WIKI_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, CachedWikiPage>>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(WIKI_CACHE_SIZE).unwrap()))
    });

/// Backlinks cache (keyed by normalized identifier -> list of linking identifiers).
pub static BACKLINKS_CACHE: std::sync::LazyLock<
    std::sync::Mutex<LruCache<String, Vec<String>>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(LruCache::new(
        NonZeroUsize::new(BACKLINKS_CACHE_SIZE).unwrap(),
    ))
});

/// Redirects cache (normalized source -> `(normalized target, created_at)`).
pub static REDIRECTS_CACHE: std::sync::LazyLock<
    std::sync::Mutex<LruCache<String, (String, u64)>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(LruCache::new(
        NonZeroUsize::new(REDIRECTS_CACHE_SIZE).unwrap(),
    ))
});

type AuthorRedirectsMap = LruCache<(String, String), (String, u64)>;

/// Author-scoped redirects cache (`(author_pubkey_hex, normalized_from)` -> `(normalized_to, created_at)`).
/// Prevents untrusted global `kind 30819` events from hijacking `/wiki/<npub>/<slug>`.
pub static AUTHOR_REDIRECTS_CACHE: std::sync::LazyLock<std::sync::Mutex<AuthorRedirectsMap>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(LruCache::new(
            NonZeroUsize::new(REDIRECTS_CACHE_SIZE).unwrap(),
        ))
    });

/// Signed-in user's NIP-51 kind `10101` preferred wiki authors (hex pubkeys).
pub static WIKI_PREFERRED_AUTHORS: GlobalSignal<Vec<String>> = GlobalSignal::new(Vec::new);

/// Signed-in user's NIP-51 kind `10102` preferred wiki relays (wss:// URLs).
pub static WIKI_USER_RELAYS: GlobalSignal<Vec<String>> = GlobalSignal::new(Vec::new);

/// Reactive counter bumped when cached wiki pages change.
pub static WIKI_CACHE_REVISION: GlobalSignal<u64> = GlobalSignal::new(|| 0);

pub fn get_cached_wiki_page_by_a_tag(a_tag: &str) -> Option<CachedWikiPage> {
    WIKI_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(a_tag)
        .cloned()
}

pub fn get_cached_wiki_page_by_npub(npub: &str, identifier: &str) -> Option<CachedWikiPage> {
    let hex = PublicKey::from_bech32(npub)
        .or_else(|_| PublicKey::from_hex(npub))
        .ok()?
        .to_hex();
    let exact = format!("{KIND_WIKI_ARTICLE}:{hex}:{identifier}");
    if let Some(hit) = get_cached_wiki_page_by_a_tag(&exact) {
        return Some(hit);
    }
    let norm = normalize_wiki_dtag(identifier);
    if norm != identifier {
        let alt = format!("{KIND_WIKI_ARTICLE}:{hex}:{norm}");
        return get_cached_wiki_page_by_a_tag(&alt);
    }
    None
}

pub fn get_cached_wiki_page_by_naddr(naddr: &str) -> Option<CachedWikiPage> {
    if let Ok(nip19) = Nip19Coordinate::from_bech32(naddr.trim()) {
        let a_tag = format!(
            "{}:{}:{}",
            nip19.coordinate.kind.as_u16(),
            nip19.coordinate.public_key.to_hex(),
            nip19.coordinate.identifier
        );
        if let Some(hit) = get_cached_wiki_page_by_a_tag(&a_tag) {
            return Some(hit);
        }
    }
    let cache = WIKI_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .find(|(_, p)| p.naddr == naddr)
        .map(|(_, p)| p.clone())
}

/// Insert a wiki page into `WIKI_CACHE` and `event_cache::ADDRESSABLES`, never
/// overwriting a newer `created_at` with an older revision.
pub fn cache_wiki_page(mut page: CachedWikiPage) {
    crate::stores::event_cache::ingest_event(&page.event);
    let a_tag = page.a_tag.clone();
    let mut cache = WIKI_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = cache.peek(&a_tag) {
        if existing.event.created_at > page.event.created_at {
            return;
        }
        // Merge seen_on relay provenance and preserve known backlinks.
        for r in &existing.seen_on {
            if !page.seen_on.contains(r) {
                page.seen_on.push(r.clone());
            }
        }
        if page.backward_links.is_empty() && !existing.backward_links.is_empty() {
            page.backward_links = existing.backward_links.clone();
        }
    }
    cache.put(a_tag, page);
    drop(cache);
    let next = WIKI_CACHE_REVISION.peek().wrapping_add(1);
    *WIKI_CACHE_REVISION.write() = next;
}

pub fn cache_wiki_pages(pages: &[CachedWikiPage]) {
    if pages.is_empty() {
        return;
    }
    let mut cache = WIKI_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let mut changed = false;
    for page in pages {
        crate::stores::event_cache::ingest_event(&page.event);
        let a_tag = page.a_tag.clone();
        let mut to_store = page.clone();
        if let Some(existing) = cache.peek(&a_tag) {
            if existing.event.created_at > to_store.event.created_at {
                continue;
            }
            for r in &existing.seen_on {
                if !to_store.seen_on.contains(r) {
                    to_store.seen_on.push(r.clone());
                }
            }
            if to_store.backward_links.is_empty() && !existing.backward_links.is_empty() {
                to_store.backward_links = existing.backward_links.clone();
            }
        }
        cache.put(a_tag, to_store);
        changed = true;
    }
    drop(cache);
    if changed {
        let next = WIKI_CACHE_REVISION.peek().wrapping_add(1);
        *WIKI_CACHE_REVISION.write() = next;
    }
}

pub fn cache_backlinks(identifier: &str, backlinks: Vec<String>) {
    let normalized = normalize_wiki_dtag(identifier);
    BACKLINKS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(normalized, backlinks);
}

pub fn get_redirect_target(identifier: &str) -> Option<String> {
    let normalized = normalize_wiki_dtag(identifier);
    REDIRECTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(&normalized)
        .map(|(target, _)| target.clone())
}

pub fn get_author_redirect_target(author_npub_or_hex: &str, identifier: &str) -> Option<String> {
    let author_hex = PublicKey::from_bech32(author_npub_or_hex)
        .or_else(|_| PublicKey::from_hex(author_npub_or_hex))
        .ok()?
        .to_hex();
    let normalized = normalize_wiki_dtag(identifier);
    AUTHOR_REDIRECTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(&(author_hex, normalized))
        .map(|(target, _)| target.clone())
}

#[cfg(test)]
pub fn cache_redirect(source: &str, target: &str) {
    let source_normalized = normalize_wiki_dtag(source);
    let target_normalized = normalize_wiki_dtag(target);
    if source_normalized == target_normalized || target_normalized.is_empty() {
        return;
    }
    REDIRECTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(source_normalized, (target_normalized, u64::MAX));
}

/// Cache a `kind 30819` redirect event in both author-scoped and community redirect caches,
/// strictly keeping the newest `created_at` per key so older events never overwrite newer ones.
pub fn cache_redirect_event(redirect: &WikiRedirect) {
    let source_normalized = normalize_wiki_dtag(&redirect.from);
    let target_normalized = normalize_wiki_dtag(&redirect.to);
    if source_normalized == target_normalized
        || source_normalized.is_empty()
        || target_normalized.is_empty()
    {
        return;
    }
    let author_hex = redirect.pubkey.to_ascii_lowercase();
    if !author_hex.is_empty() {
        let mut author_cache = AUTHOR_REDIRECTS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let key = (author_hex, source_normalized.clone());
        let replace = author_cache
            .peek(&key)
            .is_none_or(|(_, ts)| redirect.created_at > *ts);
        if replace {
            author_cache.put(key, (target_normalized.clone(), redirect.created_at));
        }
    }
    let mut cache = REDIRECTS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let replace = cache
        .peek(&source_normalized)
        .is_none_or(|(_, ts)| redirect.created_at > *ts);
    if replace {
        cache.put(source_normalized, (target_normalized, redirect.created_at));
    }
}

pub fn resolve_redirect_chain(identifier: &str) -> String {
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

/// Resolve a cycle-safe redirect chain restricted strictly to `kind 30819` redirects
/// authored by `author_npub_or_hex`.
pub fn resolve_author_redirect_chain(author_npub_or_hex: &str, identifier: &str) -> String {
    let mut current = identifier.to_string();
    let mut visited = HashSet::new();
    visited.insert(normalize_wiki_dtag(&current));
    for _ in 0..MAX_REDIRECT_HOPS {
        let Some(target) = get_author_redirect_target(author_npub_or_hex, &current) else {
            break;
        };
        let normalized_target = normalize_wiki_dtag(&target);
        if !visited.insert(normalized_target) {
            log::warn!(
                "Author wiki redirect cycle detected for '{}' starting from '{}' (revisited '{}')",
                author_npub_or_hex,
                identifier,
                target
            );
            break;
        }
        current = target;
    }
    current
}

pub fn get_all_cached_wiki_pages() -> Vec<CachedWikiPage> {
    let cache = WIKI_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.iter().map(|(_, p)| p.clone()).collect()
}

/// Clear all wiki caches and user wiki preference signals on logout/account switch.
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
    AUTHOR_REDIRECTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    *WIKI_PREFERRED_AUTHORS.write() = Vec::new();
    *WIKI_USER_RELAYS.write() = Vec::new();
    *WIKI_CACHE_REVISION.write() = 0;
}

/// Extract Djot `[Target][]` / `[display][Target]` wikilink targets alongside AsciiDoc `[[...]]`.
pub fn extract_all_wikilink_targets(content: &str) -> Vec<String> {
    let mut targets: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    // 1. AsciiDoc `[[target]]` / `[[target|display]]`
    for wl in extract_wikilinks(content) {
        let norm = normalize_wiki_dtag(&wl.target);
        if !norm.is_empty() && seen.insert(norm.clone()) {
            targets.push(norm);
        }
    }

    // 2. Djot `[term][]` / `[display][target]` reference links (parsed directly via jotdown
    //    so non-ASCII slugs are preserved without HTML-scraping percent-encoded hrefs).
    for link in nostrblue_protocol::parsing::djot::extract_djot_wikilink_targets(content) {
        let norm = normalize_wiki_dtag(&link);
        if !norm.is_empty() && seen.insert(norm.clone()) {
            targets.push(norm);
        }
    }

    targets
}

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
    let mut forward_links: Vec<String> = Vec::new();
    let mut seen_links: HashSet<String> = HashSet::new();
    for t in &article.wikilink_targets {
        let norm = normalize_wiki_dtag(t);
        if !norm.is_empty() && seen_links.insert(norm.clone()) {
            forward_links.push(norm);
        }
    }
    for t in extract_all_wikilink_targets(&event.content) {
        if seen_links.insert(t.clone()) {
            forward_links.push(t);
        }
    }
    Some(CachedWikiPage {
        event: event.clone(),
        article,
        naddr,
        a_tag,
        forward_links,
        backward_links: vec![],
        seen_on: Vec::new(),
    })
}

/// Deduplicate raw kind `30818` events by `(pubkey, d-tag)` keeping newest `created_at`.
pub fn dedup_wiki_events(events: Vec<NostrEvent>) -> Vec<CachedWikiPage> {
    let mut by_coord: HashMap<(PublicKey, String), CachedWikiPage> = HashMap::new();
    for ev in events {
        let Some(page) = parse_wiki_page_event(&ev) else {
            continue;
        };
        let key = (page.event.pubkey, page.article.identifier.clone());
        match by_coord.get(&key) {
            Some(existing) if existing.event.created_at >= page.event.created_at => {}
            _ => {
                by_coord.insert(key, page);
            }
        }
    }
    let mut list: Vec<CachedWikiPage> = by_coord.into_values().collect();
    list.sort_compact_by_key(|p| std::cmp::Reverse(p.event.created_at));
    list
}

/// Attach observed relay provenance (`seen_on` / coordinate hints) from `relay::hint_index`.
pub async fn hydrate_seen_on(page: &mut CachedWikiPage) {
    for r in relay::hint_index::hints_for_event(&page.event.id)
        .into_iter()
        .chain(relay::hint_index::hints_for_coordinate(&page.a_tag))
    {
        if !page.seen_on.contains(&r) {
            page.seen_on.push(r);
        }
    }
}

/// Sanitize, merge, deduplicate, and bound explicit `naddr` hints together with
/// an author's NIP-65 write relays for targeted ephemeral wiki lookups.
pub(crate) fn merge_wiki_lookup_relays(
    explicit_hints: &[String],
    author_write_relays: &[String],
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in explicit_hints.iter().chain(author_write_relays.iter()) {
        if out.len() >= MAX_WIKI_EXTRA_RELAY_HINTS {
            break;
        }
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || relay::is_relay_blocked(trimmed)
            || !relay::coverage::is_connectable_public_relay_url(trimmed)
        {
            continue;
        }
        let key = trimmed.trim_end_matches('/').to_ascii_lowercase();
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// Resolve an author's NIP-65 write relays and merge them with any explicit `naddr` hints.
async fn resolve_wiki_author_lookup_relays(
    author_pubkey: &PublicKey,
    explicit_hints: &[String],
) -> Vec<String> {
    let author_writes = relay::coverage::resolve_user_relays(
        &author_pubkey.to_hex(),
        relay::coverage::RelayPurpose::Write,
    )
    .await;
    merge_wiki_lookup_relays(explicit_hints, &author_writes)
}

/// Query both local DB + connected READ relays AND user's `10102` + `WIKI_DISCOVERY`
/// GOSSIP relays (`FetchProfile::Discovery` with `min_collect = 3s`) in parallel.
async fn fetch_wiki_events_with_discovery(filter: Filter) -> StdResult<Vec<NostrEvent>, String> {
    fetch_wiki_events_with_discovery_and_hints(filter, &[]).await
}

/// Query DB + connected READ relays + `WIKI_DISCOVERY` relays + bounded ephemeral
/// connections for `extra_hints` (such as author NIP-65 write relays and `naddr` hints).
async fn fetch_wiki_events_with_discovery_and_hints(
    filter: Filter,
    extra_hints: &[String],
) -> StdResult<Vec<NostrEvent>, String> {
    let db_and_read_fut =
        nostr_client::fetch_events_db_merge(filter.clone(), Duration::from_secs(12));

    let extra_relays: Vec<String> = WIKI_USER_RELAYS.peek().clone();
    let safe_hints = merge_wiki_lookup_relays(extra_hints, &[]);
    let wiki_discovery_fut = async move {
        let Some(client) = nostr_client::get_client() else {
            return Vec::new();
        };
        let wiki_urls_fut = relay::specialty::ensure_wiki_relays_connected(
            &client,
            &extra_relays,
            Duration::from_secs(4),
        );
        let ephemeral_fut = async {
            if safe_hints.is_empty() {
                None
            } else {
                Some(relay::coverage::connect_ephemeral_relays_guarded(&client, &safe_hints).await)
            }
        };
        let (mut urls, ephemeral) = futures::future::join(wiki_urls_fut, ephemeral_fut).await;
        if let Some(ref eph) = ephemeral {
            for u in &eph.connected {
                if let Ok(parsed) = RelayUrl::parse(u)
                    && !urls.contains(&parsed)
                {
                    urls.push(parsed);
                }
            }
        }
        let fetched = if urls.is_empty() {
            Vec::new()
        } else {
            let targets: Vec<(RelayUrl, Vec<Filter>)> = urls
                .into_iter()
                .map(|url| (url, vec![filter.clone()]))
                .collect();
            nostr_client::fetch(FetchTarget::Targeted(targets), FetchProfile::Discovery)
                .await
                .unwrap_or_default()
        };
        if let Some(eph) = ephemeral {
            eph.cleanup().await;
        }
        fetched
    };

    let (read_res, discovery_events) = futures::future::join(db_and_read_fut, wiki_discovery_fut).await;
    let mut combined = match read_res {
        Ok(ev) => ev,
        Err(e) if discovery_events.is_empty() => return Err(e),
        Err(_) => Vec::new(),
    };
    combined.extend(discovery_events);
    Ok(combined)
}

/// Load a pubkey's NIP-51 kind `10101` preferred wiki authors (`p` tags).
pub async fn fetch_preferred_wiki_authors(pubkey_hex: &str) -> Vec<String> {
    let Ok(pk) = PublicKey::from_hex(pubkey_hex) else {
        return Vec::new();
    };
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_WIKI_AUTHORS))
        .author(pk)
        .limit(1);
    let Ok(events) = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(6)).await else {
        return Vec::new();
    };
    let Some(latest) = events.into_iter().max_by_key(|e| e.created_at) else {
        return Vec::new();
    };
    let mut authors = Vec::new();
    for tag in latest.tags.iter() {
        if tag.kind() == "p"
            && let Some(val) = tag.content()
            && !val.trim().is_empty()
        {
            authors.push(val.to_ascii_lowercase());
        }
    }
    authors
}

/// Load a pubkey's NIP-51 kind `10102` preferred wiki relays (`relay` tags).
pub async fn fetch_user_wiki_relays(pubkey_hex: &str) -> Vec<String> {
    let Ok(pk) = PublicKey::from_hex(pubkey_hex) else {
        return Vec::new();
    };
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_WIKI_RELAYS))
        .author(pk)
        .limit(1);
    let Ok(events) = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(6)).await else {
        return Vec::new();
    };
    let Some(latest) = events.into_iter().max_by_key(|e| e.created_at) else {
        return Vec::new();
    };
    let mut urls = Vec::new();
    for tag in latest.tags.iter() {
        if (tag.kind() == "relay" || tag.kind() == "r")
            && let Some(val) = tag.content()
            && (val.starts_with("wss://") || val.starts_with("ws://"))
        {
            urls.push(val.to_string());
        }
    }
    urls
}

/// Load the signed-in user's NIP-51 kind `10101` & `10102` wiki preferences.
pub async fn load_current_user_wiki_prefs() {
    let generation = crate::stores::auth_store::session_generation();
    let Some(pk) = crate::stores::auth_store::get_pubkey() else {
        return;
    };
    let (authors, relays) = futures::future::join(
        fetch_preferred_wiki_authors(&pk),
        fetch_user_wiki_relays(&pk),
    )
    .await;
    if !crate::stores::auth_store::session_current(generation) {
        return;
    }
    *WIKI_PREFERRED_AUTHORS.write() = authors;
    *WIKI_USER_RELAYS.write() = relays;
}

pub fn wiki_pages_filter_paginated(limit: usize, until: Option<u64>) -> Filter {
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_WIKI_ARTICLE))
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    filter
}

pub fn wiki_pages_by_author_filter(pubkey: PublicKey, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_WIKI_ARTICLE))
        .author(pubkey)
        .limit(limit)
}

pub fn wiki_page_by_coord_filter(pubkey: PublicKey, identifier: &str) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_WIKI_ARTICLE))
        .author(pubkey)
        .identifier(identifier)
}

pub fn wiki_backlinks_filter(identifier: &str, limit: usize) -> Filter {
    build_backlinks_filter(identifier, limit)
}

pub fn wiki_redirect_filter(identifier: &str) -> Filter {
    let normalized = normalize_wiki_dtag(identifier);
    Filter::new()
        .kind(Kind::Custom(KIND_WIKI_REDIRECT))
        .identifier(&normalized)
}

pub fn wiki_merge_requests_filter(a_tag: &str, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_MERGE_REQUEST))
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), a_tag)
        .limit(limit)
}

/// Fetch global wiki pages with pagination + addressable dedup.
pub async fn fetch_wiki_pages(
    limit: usize,
    until: Option<u64>,
) -> StdResult<Vec<CachedWikiPage>, String> {
    let filter = wiki_pages_filter_paginated(limit, until);
    let events = fetch_wiki_events_with_discovery(filter).await?;
    let pages = dedup_wiki_events(events);
    cache_wiki_pages(&pages);
    Ok(pages)
}

/// Fetch wiki pages authored by a list of pubkeys (Following / My Pages lenses).
pub async fn fetch_wiki_pages_by_authors(
    authors: Vec<PublicKey>,
    limit: usize,
    until: Option<u64>,
) -> StdResult<Vec<CachedWikiPage>, String> {
    if authors.is_empty() {
        return Ok(Vec::new());
    }
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_WIKI_ARTICLE))
        .authors(authors)
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    let events = fetch_wiki_events_with_discovery(filter).await?;
    let pages = dedup_wiki_events(events);
    cache_wiki_pages(&pages);
    Ok(pages)
}

/// Fetch wiki pages carrying a specific `#t` hashtag topic.
pub async fn fetch_wiki_pages_by_hashtag(
    topic: &str,
    limit: usize,
    until: Option<u64>,
) -> StdResult<Vec<CachedWikiPage>, String> {
    let tag = topic.trim().to_ascii_lowercase();
    if tag.is_empty() {
        return fetch_wiki_pages(limit, until).await;
    }
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_WIKI_ARTICLE))
        .hashtag(tag)
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    let events = fetch_wiki_events_with_discovery(filter).await?;
    let pages = dedup_wiki_events(events);
    cache_wiki_pages(&pages);
    Ok(pages)
}

/// Fetch a specific author's wiki page by `npub` (or hex) and identifier.
pub async fn fetch_wiki_page(
    npub: &str,
    identifier: &str,
) -> StdResult<Option<CachedWikiPage>, String> {
    let pubkey = PublicKey::from_bech32(npub)
        .or_else(|_| PublicKey::from_hex(npub))
        .map_err(|e| format!("Invalid author pubkey: {e}"))?;
    let current = resolve_author_redirect_chain(&pubkey.to_hex(), identifier);
    let norm = normalize_wiki_dtag(&current);

    let mut identifiers = vec![current.clone()];
    if !norm.is_empty() && norm != current {
        identifiers.push(norm);
    }
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_WIKI_ARTICLE))
        .author(pubkey)
        .identifiers(identifiers);
    let author_relays = resolve_wiki_author_lookup_relays(&pubkey, &[]).await;
    let events = fetch_wiki_events_with_discovery_and_hints(filter, &author_relays).await?;
    if let Some(event) = events.into_iter().max_by_key(|e| e.created_at)
        && let Some(mut page) = parse_wiki_page_event(&event)
    {
        hydrate_seen_on(&mut page).await;
        cache_wiki_page(page.clone());
        return Ok(Some(page));
    }
    Ok(get_cached_wiki_page_by_npub(npub, &current))
}

/// Fetch all wiki pages for a given topic identifier (deduplicated per author,
/// querying both raw identifier and normalized `d`-tag across connected + wiki relays).
pub async fn fetch_wiki_pages_by_topic(
    identifier: &str,
) -> StdResult<Vec<CachedWikiPage>, String> {
    let norm = normalize_wiki_dtag(identifier);
    let mut ids = vec![identifier.to_string()];
    if !norm.is_empty() && norm != identifier {
        ids.push(norm);
    }
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_WIKI_ARTICLE))
        .identifiers(ids)
        .limit(100);
    let events = fetch_wiki_events_with_discovery(filter).await?;
    let pages = dedup_wiki_events(events);
    cache_wiki_pages(&pages);
    Ok(pages)
}

/// Rank all author versions of a topic using NIP-54 signals:
/// - Explicit `?prefer=<npub>` (if provided)
/// - Signed-in user (`is_self`)
/// - NIP-51 kind `10101` preferred wiki authors
/// - Active Web of Trust (`wot_store`, strictly silent when `Inactive`)
/// - Incoming deferrals (`defer` markers from other versions)
/// - Net NIP-25 `+`/`-` reaction votes
/// - Newest `created_at` tie-breaker
pub async fn rank_wiki_topic_versions(
    pages: Vec<CachedWikiPage>,
    prefer_npub_or_hex: Option<&str>,
) -> Vec<RankedWikiVersion> {
    if pages.is_empty() {
        return Vec::new();
    }

    let prefer_hex = prefer_npub_or_hex.and_then(|raw| {
        PublicKey::from_bech32(raw)
            .or_else(|_| PublicKey::from_hex(raw))
            .ok()
            .map(|pk| pk.to_hex())
    });
    let my_pubkey = crate::stores::auth_store::get_pubkey();
    let wot_active = wot_store::is_wot_active();

    let mut good_authors: HashSet<String> = WIKI_PREFERRED_AUTHORS
        .peek()
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    if let Some(ref pref_pk) = prefer_hex {
        for a in fetch_preferred_wiki_authors(pref_pk).await {
            good_authors.insert(a);
        }
    }

    // Batch-fetch NIP-25 reactions across all candidate version event IDs.
    let ids: Vec<EventId> = pages.iter().map(|p| p.event.id).collect();
    let reaction_filter = Filter::new()
        .kind(Kind::Reaction)
        .events(ids)
        .limit(1000);
    let reactions = nostr_client::fetch_events_db_merge(reaction_filter, Duration::from_secs(6))
        .await
        .unwrap_or_default();

    // Deduplicate reactions per (target_event_id, reactor_pubkey), keeping newest.
    let mut latest_react: HashMap<(EventId, PublicKey), &NostrEvent> = HashMap::new();
    for r in &reactions {
        let Some(target_id) = r
            .tags
            .iter()
            .rev()
            .find(|t| t.kind() == "e")
            .and_then(|t| t.content())
            .and_then(|hex| EventId::from_hex(hex).ok())
        else {
            continue;
        };
        let key = (target_id, r.pubkey);
        match latest_react.get(&key) {
            Some(prev) if prev.created_at >= r.created_at => {}
            _ => {
                latest_react.insert(key, r);
            }
        }
    }

    let mut votes: HashMap<EventId, (usize, usize)> = HashMap::new();
    for ((target_id, _), r) in latest_react {
        let c = r.content.trim();
        let entry = votes.entry(target_id).or_insert((0, 0));
        if c == "-" || c == "👎" {
            entry.1 += 1;
        } else if c == "+" || c.is_empty() || c == "👍" || c == "❤️" || c == "🧡" {
            entry.0 += 1;
        }
    }

    // Count incoming deferrals pointing to each candidate coordinate.
    let mut deferrals_in: HashMap<String, u32> = HashMap::new();
    for p in &pages {
        if let Some(ref defer_coord) = p.article.defer_to {
            *deferrals_in.entry(defer_coord.clone()).or_insert(0) += 1;
        }
    }

    let mut by_coord: HashMap<String, (CachedWikiPage, usize, usize, Option<String>)> =
        HashMap::new();
    let mut ranks: Vec<WikiVersionRank> = Vec::with_capacity(pages.len());

    for page in pages {
        let pk_hex = page.event.pubkey.to_hex();
        let (pos, neg) = votes.get(&page.event.id).copied().unwrap_or((0, 0));
        let score = (pos as i64) - (neg as i64);
        let deferred_to_pubkey = page.article.defer_to.as_deref().and_then(|coord| {
            coord.split(':').nth(1).map(str::to_string)
        });
        let rank = WikiVersionRank {
            coordinate: page.a_tag.clone(),
            pubkey: pk_hex.clone(),
            created_at: page.event.created_at.as_secs(),
            is_preferred: prefer_hex
                .as_deref()
                .is_some_and(|pref| pref.eq_ignore_ascii_case(&pk_hex)),
            is_self: my_pubkey
                .as_deref()
                .is_some_and(|me| me.eq_ignore_ascii_case(&pk_hex)),
            is_good_wiki_author: good_authors.contains(&pk_hex.to_ascii_lowercase()),
            in_wot: wot_active && wot_store::is_known_or_trusted(&pk_hex),
            reaction_score: score,
            deferrals_in: deferrals_in.get(&page.a_tag).copied().unwrap_or(0),
            has_deferred_out: page.article.defer_to.is_some(),
        };
        by_coord.insert(page.a_tag.clone(), (page, pos, neg, deferred_to_pubkey));
        ranks.push(rank);
    }

    rank_wiki_versions(&mut ranks);

    ranks
        .into_iter()
        .filter_map(|rank| {
            let (page, positive_votes, negative_votes, deferred_to_pubkey) =
                by_coord.remove(&rank.coordinate)?;
            Some(RankedWikiVersion {
                page,
                rank,
                positive_votes,
                negative_votes,
                deferred_to_pubkey,
            })
        })
        .collect()
}

/// Fetch a wiki page by `naddr` (preserving all embedded relay hints via `fetch_event_by_id`).
pub async fn fetch_wiki_page_by_naddr(naddr: &str) -> StdResult<Option<CachedWikiPage>, String> {
    if let Ok(Some(located)) = nostr_client::fetch_event_by_id(naddr, FetchProfile::Std).await
        && let Some(mut page) = parse_wiki_page_event(&located.event)
    {
        hydrate_seen_on(&mut page).await;
        cache_wiki_page(page.clone());
        return Ok(Some(page));
    }
    if let Some(page) = get_cached_wiki_page_by_naddr(naddr) {
        return Ok(Some(page));
    }
    let nip19 = Nip19Coordinate::from_bech32(naddr.trim())
        .map_err(|e| format!("Invalid naddr: {e}"))?;
    let identifier = nip19.coordinate.identifier;
    if identifier.is_empty() {
        return Err("No identifier in naddr".to_string());
    }
    let filter = wiki_page_by_coord_filter(nip19.coordinate.public_key, &identifier);
    let explicit_hints: Vec<String> = nip19.relays.iter().map(|r| r.to_string()).collect();
    let merged_relays =
        resolve_wiki_author_lookup_relays(&nip19.coordinate.public_key, &explicit_hints).await;
    let events = fetch_wiki_events_with_discovery_and_hints(filter, &merged_relays).await?;
    if let Some(event) = events.into_iter().max_by_key(|e| e.created_at)
        && let Some(mut page) = parse_wiki_page_event(&event)
    {
        hydrate_seen_on(&mut page).await;
        cache_wiki_page(page.clone());
        return Ok(Some(page));
    }
    Ok(None)
}

/// Fetch `#w` backlinks across **both** `kind 30818` wiki pages and `kind 30041`
/// publication sections.
pub async fn fetch_wiki_backlink_items(
    identifier: &str,
    limit: usize,
) -> StdResult<Vec<WikiBacklinkItem>, String> {
    let filter = wiki_backlinks_filter(identifier, limit);
    let events = fetch_wiki_events_with_discovery(filter).await?;
    let mut by_coord: HashMap<(u16, PublicKey, String), WikiBacklinkItem> = HashMap::new();
    let mut wiki_pages_to_cache: Vec<CachedWikiPage> = Vec::new();

    for ev in events {
        let kind_u16 = ev.kind.as_u16();
        let d_tag = ev.tags.identifier().unwrap_or_default().to_string();
        if d_tag.is_empty() {
            continue;
        }
        let key = (kind_u16, ev.pubkey, d_tag.clone());
        if by_coord
            .get(&key)
            .is_some_and(|existing| existing.event.created_at >= ev.created_at)
        {
            continue;
        }
        let title = ev
            .tags
            .iter()
            .find(|t| t.kind() == "title")
            .and_then(|t| t.content())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
            .or_else(|| extract_asciidoc_heading_title(&ev.content))
            .unwrap_or_else(|| d_tag.replace('-', " "));
        let summary = ev
            .tags
            .iter()
            .find(|t| t.kind() == "summary")
            .and_then(|t| t.content())
            .map(str::to_string);
        let naddr = Coordinate::new(ev.kind, ev.pubkey)
            .identifier(&d_tag)
            .to_bech32()
            .unwrap_or_default();
        if kind_u16 == KIND_WIKI_ARTICLE
            && let Some(p) = parse_wiki_page_event(&ev)
        {
            wiki_pages_to_cache.push(p);
        }
        by_coord.insert(
            key,
            WikiBacklinkItem {
                author_pubkey: ev.pubkey.to_hex(),
                event: ev,
                kind: kind_u16,
                title,
                identifier: d_tag,
                summary,
                naddr,
            },
        );
    }

    if !wiki_pages_to_cache.is_empty() {
        cache_wiki_pages(&wiki_pages_to_cache);
    }

    let mut items: Vec<WikiBacklinkItem> = by_coord.into_values().collect();
    items.sort_compact_by_key(|i| std::cmp::Reverse(i.event.created_at));
    let backlink_ids: Vec<String> = items.iter().map(|i| i.identifier.clone()).collect();
    cache_backlinks(identifier, backlink_ids);
    Ok(items)
}

/// Fetch wiki pages by author (deduplicated per `d`-tag).
pub async fn fetch_wiki_pages_by_author(
    pubkey_hex: &str,
    limit: usize,
) -> StdResult<Vec<CachedWikiPage>, String> {
    let pubkey = PublicKey::from_hex(pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let filter = wiki_pages_by_author_filter(pubkey, limit);
    let author_relays = resolve_wiki_author_lookup_relays(&pubkey, &[]).await;
    let events = fetch_wiki_events_with_discovery_and_hints(filter, &author_relays).await?;
    let pages = dedup_wiki_events(events);
    cache_wiki_pages(&pages);
    Ok(pages)
}

/// Fetch redirects (`kind 30819`) for a specific slug.
pub async fn fetch_wiki_redirects_for_slug(slug: &str) -> StdResult<Vec<WikiRedirect>, String> {
    let filter = wiki_redirect_filter(slug);
    let events = fetch_wiki_events_with_discovery(filter).await?;
    let mut redirects: Vec<WikiRedirect> = events
        .iter()
        .filter_map(|e| parse_wiki_redirect(e).ok())
        .collect();
    redirects.sort_compact_by_key(|r| std::cmp::Reverse(r.created_at));
    for r in &redirects {
        cache_redirect_event(r);
    }
    Ok(redirects)
}

pub async fn fetch_wiki_merge_requests(
    a_tag: &str,
    limit: usize,
) -> StdResult<Vec<WikiMergeRequest>, String> {
    let filter = wiki_merge_requests_filter(a_tag, limit);
    let author_relays = match a_tag
        .split(':')
        .nth(1)
        .and_then(|hex| PublicKey::from_hex(hex).ok())
    {
        Some(pk) => resolve_wiki_author_lookup_relays(&pk, &[]).await,
        None => Vec::new(),
    };
    let events = fetch_wiki_events_with_discovery_and_hints(filter, &author_relays).await?;
    let mut merge_requests: Vec<WikiMergeRequest> = events
        .iter()
        .filter_map(|e| parse_merge_request(e).ok())
        .collect();
    merge_requests.sort_compact_by_key(|r| std::cmp::Reverse(r.created_at));
    Ok(merge_requests)
}

/// Fetch author's NIP-25 `+`/`-` reactions on kind `818` merge request events
/// to determine which MRs were already accepted (`+`) or rejected (`-`).
pub async fn fetch_mr_decisions_by_author(
    author_pubkey_hex: &str,
    mr_event_ids: &[String],
) -> HashMap<String, char> {
    let Ok(author_pk) = PublicKey::from_hex(author_pubkey_hex) else {
        return HashMap::new();
    };
    let ids: Vec<EventId> = mr_event_ids
        .iter()
        .filter_map(|hex| EventId::from_hex(hex).ok())
        .collect();
    if ids.is_empty() {
        return HashMap::new();
    }
    let filter = Filter::new()
        .kind(Kind::Reaction)
        .author(author_pk)
        .events(ids)
        .limit(200);
    let Ok(events) = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(6)).await else {
        return HashMap::new();
    };
    let mut decisions: HashMap<String, (u64, char)> = HashMap::new();
    for ev in events {
        let Some(target_id) = ev
            .tags
            .iter()
            .rev()
            .find(|t| t.kind() == "e")
            .and_then(|t| t.content())
        else {
            continue;
        };
        let c = ev.content.trim();
        let mark = if c == "-" || c == "👎" {
            '-'
        } else if c == "+" || c.is_empty() || c == "👍" || c == "❤️" {
            '+'
        } else {
            continue;
        };
        let ts = ev.created_at.as_secs();
        match decisions.get(target_id) {
            Some((prev_ts, _)) if *prev_ts >= ts => {}
            _ => {
                decisions.insert(target_id.to_string(), (ts, mark));
            }
        }
    }
    decisions.into_iter().map(|(k, (_, v))| (k, v)).collect()
}

/// Dual-path wiki search:
/// 1. Exact `#d` lookup (`normalize_wiki_dtag(query)` — preserves digits & Unicode)
/// 2. NIP-50 full-text search across search relays + `WIKI_DISCOVERY` relays + local cache scan
pub async fn search_wiki_pages(
    query: &str,
    limit: usize,
) -> StdResult<Vec<CachedWikiPage>, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let query_lower = trimmed.to_lowercase();
    let query_normalized = normalize_wiki_dtag(trimmed);

    // Path 1: exact #d topic lookup
    let exact_fut = async {
        if query_normalized.is_empty() {
            Vec::new()
        } else {
            fetch_wiki_pages_by_topic(&query_normalized)
                .await
                .unwrap_or_default()
        }
    };

    // Path 2: NIP-50 full-text search across search relays + connected relays
    let nip50_fut = async {
        let search_filter = Filter::new()
            .kind(Kind::Custom(KIND_WIKI_ARTICLE))
            .search(trimmed)
            .limit(limit);
        let mut combined = nostr_client::fetch_events_db_merge(
            search_filter.clone(),
            Duration::from_secs(8),
        )
        .await
        .unwrap_or_default();

        if let Some(client) = nostr_client::get_client() {
            let search_urls =
                crate::services::search::search_relays::get_connected_search_relays(&client).await;
            let targets: Vec<(RelayUrl, Vec<Filter>)> = search_urls
                .into_iter()
                .filter_map(|u| RelayUrl::parse(&u).ok())
                .map(|url| (url, vec![search_filter.clone()]))
                .collect();
            if !targets.is_empty()
                && let Ok(hits) =
                    nostr_client::fetch(FetchTarget::Targeted(targets), FetchProfile::Discovery)
                        .await
            {
                combined.extend(hits);
            }
            // Also probe wiki discovery relays for NIP-50 (e.g. nostr.wine supports NIP-50!).
            let wiki_urls = relay::specialty::ensure_wiki_relays_connected(
                &client,
                &[],
                Duration::from_secs(4),
            )
            .await;
            let wiki_targets: Vec<(RelayUrl, Vec<Filter>)> = wiki_urls
                .into_iter()
                .map(|url| (url, vec![search_filter.clone()]))
                .collect();
            if !wiki_targets.is_empty()
                && let Ok(hits) =
                    nostr_client::fetch(FetchTarget::Targeted(wiki_targets), FetchProfile::Discovery)
                        .await
            {
                combined.extend(hits);
            }
        }
        dedup_wiki_events(combined)
    };

    let (exact_hits, nip50_hits) = futures::future::join(exact_fut, nip50_fut).await;

    // Merge local cache matches as an instant fallback.
    let cached_hits: Vec<CachedWikiPage> = get_all_cached_wiki_pages()
        .into_iter()
        .filter(|p| {
            (!query_normalized.is_empty() && p.article.identifier.contains(&query_normalized))
                || p.article.title.to_lowercase().contains(&query_lower)
                || p.article
                    .summary
                    .as_deref()
                    .is_some_and(|s| s.to_lowercase().contains(&query_lower))
                || p.event.content.to_lowercase().contains(&query_lower)
        })
        .collect();

    let mut by_coord: HashMap<(PublicKey, String), CachedWikiPage> = HashMap::new();
    for page in exact_hits.into_iter().chain(nip50_hits).chain(cached_hits) {
        let key = (page.event.pubkey, page.article.identifier.clone());
        match by_coord.get(&key) {
            Some(existing) if existing.event.created_at >= page.event.created_at => {}
            _ => {
                by_coord.insert(key, page);
            }
        }
    }

    let mut results: Vec<CachedWikiPage> = by_coord.into_values().collect();
    cache_wiki_pages(&results);
    // Prioritize exact slug matches, then title matches, then newest.
    results.sort_compact_by(|a, b| {
        let a_exact = !query_normalized.is_empty() && a.article.identifier == query_normalized;
        let b_exact = !query_normalized.is_empty() && b.article.identifier == query_normalized;
        let a_title = a.article.title.to_lowercase().contains(&query_lower);
        let b_title = b.article.title.to_lowercase().contains(&query_lower);
        b_exact
            .cmp(&a_exact)
            .then_with(|| b_title.cmp(&a_title))
            .then_with(|| b.event.created_at.cmp(&a.event.created_at))
    });
    results.truncate(limit);
    Ok(results)
}

/// Publish a NIP-54 wiki page (`kind 30818`) with full metadata:
/// always preserves `title` capitalization, emits format-accurate `m` + NKBIP-06 `M` tags,
/// `t` topic tags, `w` wikilink tags, optional `fork` / `defer` 4-element `a`+`e` tags,
/// NIP-31 `alt`, and `PublishOptions`, warming `WIKI_CACHE` and `event_cache`.
pub async fn publish_wiki_page_full(
    params: WikiPublishParams,
) -> StdResult<PublishedWikiPage, String> {
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer attached".to_string());
    }
    let title = params.title.trim();
    if title.is_empty() {
        return Err("Title is required".to_string());
    }
    let d_tag = params
        .identifier
        .as_deref()
        .map(normalize_wiki_dtag)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| normalize_wiki_dtag(title));
    if d_tag.is_empty() {
        return Err("Identifier could not be derived from title".to_string());
    }

    let format = params.format.unwrap_or_else(|| {
        detect_content_format_for_event(&params.content, Some(KIND_WIKI_ARTICLE), None, None)
    });

    let mut tags: Vec<Tag> = vec![
        Tag::identifier(&d_tag),
        // Always emit `title` tag so capitalization (e.g. "Bitcoin", "NIP-54") is never lost!
        Tag::custom("title", vec![title.to_string()]),
        Tag::custom("m", vec![format.mime_type().to_string()]),
        Tag::custom(
            "M",
            vec![build_mime_filter_tag(CATEGORY_ARTICLE, USE_WIKI, true)],
        ),
        Tag::custom("alt", vec![format!("Wiki article: {title}")]),
    ];

    if let Some(ref s) = params.summary
        && !s.trim().is_empty()
    {
        tags.push(Tag::custom("summary", vec![s.trim().to_string()]));
    }

    for topic in &params.topics {
        let clean = topic.trim().trim_start_matches('#').to_lowercase();
        if !clean.is_empty() {
            tags.push(Tag::hashtag(clean));
        }
    }

    // Emit `w` tags for both Djot and AsciiDoc wikilinks.
    let mut emitted_w: HashSet<String> = HashSet::new();
    for target in extract_all_wikilink_targets(&params.content) {
        if emitted_w.insert(target.clone()) {
            tags.push(Tag::custom("w", vec![target]));
        }
    }

    // Optional NIP-54 fork tags (`a` + `e` with 4th-element `"fork"` marker).
    if let Some((ref fork_a, ref fork_e, ref hint)) = params.fork_source {
        let relay_hint = hint.clone().unwrap_or_default();
        if !fork_a.is_empty() {
            tags.push(Tag::custom(
                "a",
                vec![fork_a.clone(), relay_hint.clone(), "fork".to_string()],
            ));
        }
        if !fork_e.is_empty() {
            tags.push(Tag::custom(
                "e",
                vec![fork_e.clone(), relay_hint, "fork".to_string()],
            ));
        }
    }

    // Optional NIP-54 defer tags (`a` + `e` with 4th-element `"defer"` marker).
    if let Some((ref defer_a, ref defer_e, ref hint)) = params.defer_target {
        let relay_hint = hint.clone().unwrap_or_default();
        if !defer_a.is_empty() {
            tags.push(Tag::custom(
                "a",
                vec![defer_a.clone(), relay_hint.clone(), "defer".to_string()],
            ));
        }
        if !defer_e.is_empty() {
            tags.push(Tag::custom(
                "e",
                vec![defer_e.clone(), relay_hint, "defer".to_string()],
            ));
        }
    }

    if let Some(ref opts) = params.publish_options {
        tags.extend(opts.to_nostr_tags());
    }

    let builder = EventBuilder::new(Kind::Custom(KIND_WIKI_ARTICLE), &params.content).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign: {e}"))?;
    let signed = event.clone();
    crate::stores::publish_queue::enqueue_and_await(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("wiki".to_string()),
        None,
        HashMap::new(),
    )
    .await?;

    let page = parse_wiki_page_event(&signed)
        .ok_or_else(|| "Published wiki event failed to parse".to_string())?;
    cache_wiki_page(page);

    let npub = signed
        .pubkey
        .to_bech32()
        .unwrap_or_else(|_| signed.pubkey.to_hex());

    Ok(PublishedWikiPage {
        npub,
        identifier: d_tag,
    })
}

/// Publish a NIP-54 deference (`defer`) pointing to another author's version of a topic.
pub async fn publish_wiki_deferral(
    target_page: &CachedWikiPage,
    reason: Option<&str>,
) -> StdResult<PublishedWikiPage, String> {
    let relay_hint = target_page.seen_on.first().cloned();
    let body = reason
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Deferred to nostr:{}", target_page.naddr));
    publish_wiki_page_full(WikiPublishParams {
        title: target_page.article.title.clone(),
        content: body,
        identifier: Some(target_page.article.identifier.clone()),
        summary: Some("Deferred to another author's version".to_string()),
        defer_target: Some((
            target_page.a_tag.clone(),
            target_page.event.id.to_hex(),
            relay_hint,
        )),
        ..Default::default()
    })
    .await
}

/// Build NIP-54 Merge Request (`kind 818`) tags, including the required `"source"` marker
/// on the proposed fork's `e` tag and the optional unmarked base-version `e` tag when known.
pub(crate) fn build_merge_request_tags(
    target_a_tag: &str,
    target_pubkey: PublicKey,
    source_id: EventId,
    relay_hint: &str,
    base_event_id: Option<EventId>,
    base_relay_hint: Option<&str>,
) -> Vec<Tag> {
    let mut tags: Vec<Tag> = vec![
        Tag::custom("a", vec![target_a_tag.to_string(), relay_hint.to_string()]),
        // NIP-54 requires the `"source"` marker on the `e` tag referencing the proposed fork.
        Tag::custom(
            "e",
            vec![
                source_id.to_hex(),
                relay_hint.to_string(),
                "source".to_string(),
            ],
        ),
        Tag::public_key(target_pubkey),
        Tag::custom("alt", vec!["Wiki merge request".to_string()]),
    ];
    if let Some(base_id) = base_event_id {
        let base_hint = base_relay_hint
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(relay_hint);
        // NIP-54 optional base-version `e` tag (without `"source"` marker) for cross-client diffing.
        tags.push(Tag::custom(
            "e",
            vec![base_id.to_hex(), base_hint.to_string()],
        ));
    }
    tags
}

/// Validate all NIP-54 merge acceptance invariants BEFORE signing a replacement `kind 30818` page.
///
/// Fails closed unless:
/// 1. `source_event` is a cryptographically valid `kind 30818` event that parses cleanly;
/// 2. `source_event.id` matches `request.source_event_id`;
/// 3. `active_pubkey` owns `current_page` (`current_page.event.pubkey == *active_pubkey`);
/// 4. `request.destination` matches `current_page.a_tag` (and `request.destination_author`,
///    when present, matches `current_page.event.pubkey`).
pub(crate) fn validate_merge_request_acceptance(
    current_page: &CachedWikiPage,
    request: &WikiMergeRequest,
    source_event: &NostrEvent,
    active_pubkey: &PublicKey,
) -> StdResult<WikiArticle, String> {
    if source_event.kind != Kind::Custom(KIND_WIKI_ARTICLE) {
        return Err(format!(
            "Merge source event has invalid kind {} (expected {})",
            source_event.kind.as_u16(),
            KIND_WIKI_ARTICLE
        ));
    }
    source_event
        .verify()
        .map_err(|e| format!("Merge source event signature verification failed: {e}"))?;
    let parsed = parse_wiki_article(source_event)
        .map_err(|e| format!("Merge source event is not a valid wiki article: {e}"))?;
    if !source_event
        .id
        .to_hex()
        .eq_ignore_ascii_case(request.source_event_id.trim())
    {
        return Err("Merge source event ID does not match merge request".to_string());
    }
    if current_page.event.pubkey != *active_pubkey {
        return Err(
            "Only the destination wiki article's author can accept a merge request".to_string(),
        );
    }
    if request.destination.trim() != current_page.a_tag {
        return Err(
            "Merge request destination coordinate does not match the current wiki page".to_string(),
        );
    }
    if !request.destination_author.trim().is_empty()
        && !request
            .destination_author
            .trim()
            .eq_ignore_ascii_case(&current_page.event.pubkey.to_hex())
    {
        return Err(
            "Merge request destination author does not match the current wiki page".to_string(),
        );
    }
    Ok(parsed)
}

/// Publish a NIP-54 Merge Request (`kind 818`) with the required `"source"` marker on `e`
/// and optional unmarked base-version `e` tag when a fork base exists.
pub async fn publish_merge_request(
    target_a_tag: &str,
    target_pubkey_hex: &str,
    source_event_id: &str,
    base_event_id: Option<&str>,
    base_relay_hint: Option<&str>,
    reason: Option<&str>,
) -> StdResult<String, String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer attached".to_string());
    }
    let active_pubkey = nostr_client::get_cached_pubkey()?;
    let target_pubkey = PublicKey::from_hex(target_pubkey_hex)
        .map_err(|e| format!("Invalid target pubkey: {e}"))?;
    let source_id = EventId::from_hex(source_event_id)
        .map_err(|e| format!("Invalid source event ID: {e}"))?;
    let base_id = base_event_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|raw| EventId::from_hex(raw).ok());
    let relay_hint = relay::nip65::get_write_relays()
        .into_iter()
        .next()
        .unwrap_or_default();

    let tags = build_merge_request_tags(
        target_a_tag,
        target_pubkey,
        source_id,
        &relay_hint,
        base_id,
        base_relay_hint,
    );
    let content = reason.unwrap_or("");
    let builder = EventBuilder::new(Kind::Custom(KIND_MERGE_REQUEST), content).tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder_for_session(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("wiki".to_string()),
        Some(active_pubkey),
        session_gen,
        None,
    )
    .await
    .map_err(|e| format!("Failed to sign: {e}"))?;
    Ok(event.id.to_hex())
}

pub async fn fetch_wiki_source_event(event_id_hex: &str) -> StdResult<Option<NostrEvent>, String> {
    let located = nostr_client::fetch_event_by_id(event_id_hex, FetchProfile::Ui)
        .await
        .map_err(|e| e.to_string())?;
    let Some(loc) = located else {
        return Ok(None);
    };
    if loc.event.kind != Kind::Custom(KIND_WIKI_ARTICLE) {
        return Err(format!(
            "Source event has invalid kind {} (expected {})",
            loc.event.kind.as_u16(),
            KIND_WIKI_ARTICLE
        ));
    }
    loc.event
        .verify()
        .map_err(|e| format!("Source event failed signature verification: {e}"))?;
    Ok(Some(loc.event))
}

/// Accept a NIP-54 merge request: fails closed on kind/signature/ownership/coordinate
/// validation BEFORE signing, publishes a monotonic-timestamp `kind 30818` preserving
/// title/summary/topics/format with `"merge"` attribution tags via session-guarded
/// `publish_queue`, warms `WIKI_CACHE`, AND publishes a NIP-25 `+` reaction on the
/// `kind 818` MR event.
pub async fn accept_wiki_merge_request(
    current_page: &CachedWikiPage,
    request: &WikiMergeRequest,
    source_event: &NostrEvent,
) -> StdResult<CachedWikiPage, String> {
    accept_wiki_merge_request_with_content(current_page, request, source_event, None).await
}

/// Accept a NIP-54 merge request using an optional author-reviewed merge buffer
/// (`merged_content_override`) so concurrent edits on `current_page` are never blindly clobbered.
pub async fn accept_wiki_merge_request_with_content(
    current_page: &CachedWikiPage,
    request: &WikiMergeRequest,
    source_event: &NostrEvent,
    merged_content_override: Option<&str>,
) -> StdResult<CachedWikiPage, String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer attached".to_string());
    }
    let active_pubkey = nostr_client::get_cached_pubkey()?;
    let source_parsed =
        validate_merge_request_acceptance(current_page, request, source_event, &active_pubkey)?;

    let d_tag = current_page.article.identifier.clone();
    let title = if source_parsed.title.trim().is_empty() {
        current_page.article.title.clone()
    } else {
        source_parsed.title.clone()
    };
    let summary = source_parsed
        .summary
        .clone()
        .or_else(|| current_page.article.summary.clone());
    let mut topics = current_page.article.topics.clone();
    for t in &source_parsed.topics {
        if !topics.contains(t) {
            topics.push(t.clone());
        }
    }
    let merged_content = merged_content_override
        .map(str::to_string)
        .unwrap_or_else(|| source_event.content.clone());
    if merged_content.trim().is_empty() {
        return Err("Merged content cannot be empty".to_string());
    }
    let source_mime = source_event
        .tags
        .iter()
        .find(|t| t.kind() == "m")
        .and_then(|t| t.content());
    let format = detect_content_format_for_event(
        &merged_content,
        Some(KIND_WIKI_ARTICLE),
        source_mime,
        Some(source_event.created_at.as_secs()),
    );

    let mut tags: Vec<Tag> = vec![
        Tag::identifier(&d_tag),
        Tag::custom("title", vec![title.clone()]),
        Tag::custom("m", vec![format.mime_type().to_string()]),
        Tag::custom(
            "M",
            vec![build_mime_filter_tag(CATEGORY_ARTICLE, USE_WIKI, true)],
        ),
        Tag::custom("alt", vec![format!("Wiki article: {title}")]),
    ];
    if let Some(ref s) = summary
        && !s.trim().is_empty()
    {
        tags.push(Tag::custom("summary", vec![s.clone()]));
    }
    for topic in &topics {
        tags.push(Tag::hashtag(topic.clone()));
    }
    let wikilinks = extract_wikilinks(&merged_content);
    tags.extend(wikilinks_to_tags(&wikilinks));
    for target in extract_all_wikilink_targets(&merged_content) {
        if !wikilinks
            .iter()
            .any(|w| normalize_wiki_dtag(&w.target) == target)
        {
            tags.push(Tag::custom("w", vec![target]));
        }
    }
    // NIP-54 attribution: link the merged source event and fork contributor.
    tags.push(Tag::custom(
        "e",
        vec![source_event.id.to_hex(), String::new(), "merge".to_string()],
    ));
    if let Ok(requester_pk) = PublicKey::from_hex(&request.pubkey) {
        tags.push(Tag::public_key(requester_pk));
    }

    let created_at = nostrblue_protocol::event::next_monotonic_created_at(
        current_page.event.created_at.as_secs(),
        crate::platform::timestamp::now_secs(),
    );
    let builder = EventBuilder::new(Kind::Custom(KIND_WIKI_ARTICLE), &merged_content)
        .tags(tags)
        .custom_created_at(created_at);
    let published = crate::stores::publish_queue::enqueue_builder_for_session(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("wiki".to_string()),
        Some(active_pubkey),
        session_gen,
        None,
    )
    .await
    .map_err(|e| format!("Failed to publish merged wiki page: {e}"))?;

    // Per NIP-54, publish a `+` reaction tagging the accepted kind 818 merge request.
    if crate::stores::auth_store::session_current(session_gen) {
        let _ = nostr_client::publish_reaction(
            request.event_id.clone(),
            request.pubkey.clone(),
            "+".to_string(),
            None,
        )
        .await;
    }

    let mut updated = parse_wiki_page_event(&published)
        .ok_or_else(|| "Merged wiki event failed to parse".to_string())?;
    updated.backward_links = current_page.backward_links.clone();
    if crate::stores::auth_store::session_current(session_gen) {
        cache_wiki_page(updated.clone());
    }
    Ok(updated)
}

/// Reject a NIP-54 merge request by publishing a NIP-25 `-` reaction on the `kind 818` event.
pub async fn reject_wiki_merge_request(request: &WikiMergeRequest) -> StdResult<String, String> {
    nostr_client::publish_reaction(
        request.event_id.clone(),
        request.pubkey.clone(),
        "-".to_string(),
        None,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_normalize_for_filter() {
        assert_eq!(normalize_wiki_dtag("Hello World!"), "hello-world");
        assert_eq!(normalize_wiki_dtag("NIP-54"), "nip-54");
    }

    #[test]
    fn test_redirect_chain_breaks_cycles_and_bounds_hops() {
        cache_redirect("self-loop-test", "self-loop-test");
        assert_eq!(get_redirect_target("self-loop-test"), None);

        cache_redirect("cycle-a-test", "cycle-b-test");
        cache_redirect("cycle-b-test", "cycle-a-test");
        assert_eq!(resolve_redirect_chain("cycle-a-test"), "cycle-b-test");

        cache_redirect("hop-a-test", "hop-b-test");
        cache_redirect("hop-b-test", "hop-c-test");
        cache_redirect("hop-c-test", "hop-d-test");
        cache_redirect("hop-d-test", "hop-e-test");
        cache_redirect("hop-e-test", "hop-f-test");
        cache_redirect("hop-f-test", "hop-g-test");
        assert_eq!(resolve_redirect_chain("hop-a-test"), "hop-f-test");
    }

    #[test]
    fn test_author_scoped_redirects_and_newest_precedence() {
        let author_a = Keys::generate().public_key().to_hex();
        let author_b = Keys::generate().public_key().to_hex();

        let newer = WikiRedirect {
            event_id: "1".repeat(64),
            pubkey: author_a.clone(),
            from: "old-slug-f5".to_string(),
            to: "new-target-f5".to_string(),
            created_at: 200,
        };
        let older = WikiRedirect {
            event_id: "2".repeat(64),
            pubkey: author_a.clone(),
            from: "old-slug-f5".to_string(),
            to: "stale-target-f5".to_string(),
            created_at: 100,
        };
        // Insert newest first, then older — newest must still win.
        cache_redirect_event(&newer);
        cache_redirect_event(&older);

        assert_eq!(
            resolve_author_redirect_chain(&author_a, "old-slug-f5"),
            "new-target-f5"
        );
        // Author B's route must NOT be hijacked by Author A's redirect.
        assert_eq!(
            resolve_author_redirect_chain(&author_b, "old-slug-f5"),
            "old-slug-f5"
        );
        assert_eq!(
            get_redirect_target("old-slug-f5").as_deref(),
            Some("new-target-f5")
        );
    }

    #[test]
    fn test_merge_wiki_lookup_relays_merges_author_write_and_filters_unsafe_hints() {
        let merged = merge_wiki_lookup_relays(
            &[
                "ws://127.0.0.1:8080".to_string(),
                "wss://hint.example.com".to_string(),
                "ws://public.example".to_string(),
            ],
            &[
                "wss://hint.example.com/".to_string(),
                "wss://author-write.example.com".to_string(),
                "wss://[::ffff:127.0.0.1]".to_string(),
                "wss://169.254.169.254".to_string(),
            ],
        );
        assert_eq!(
            merged,
            vec![
                "wss://hint.example.com".to_string(),
                "wss://author-write.example.com".to_string(),
            ]
        );
    }

    #[test]
    fn test_parse_wiki_page_event_uses_asciidoc_heading_fallback() {
        let keys = Keys::generate();
        let ev = EventBuilder::new(
            Kind::Custom(KIND_WIKI_ARTICLE),
            "= Nostr Protocol Overview\n\nBody text.",
        )
        .tags([Tag::identifier("nostr-protocol-overview")])
        .finalize(&keys)
        .unwrap();
        let page = parse_wiki_page_event(&ev).expect("valid wiki event");
        assert_eq!(page.article.title, "Nostr Protocol Overview");
    }

    #[test]
    fn test_validate_merge_request_acceptance_fails_closed() {
        let dest_keys = Keys::generate();
        let contrib_keys = Keys::generate();
        let other_keys = Keys::generate();

        let dest_ev = EventBuilder::new(Kind::Custom(KIND_WIKI_ARTICLE), "Original body")
            .tags([
                Tag::identifier("bitcoin"),
                Tag::custom("title", vec!["Bitcoin"]),
            ])
            .finalize(&dest_keys)
            .unwrap();
        let current_page = parse_wiki_page_event(&dest_ev).unwrap();

        let source_ev = EventBuilder::new(Kind::Custom(KIND_WIKI_ARTICLE), "Improved body")
            .tags([
                Tag::identifier("bitcoin"),
                Tag::custom("title", vec!["Bitcoin"]),
            ])
            .finalize(&contrib_keys)
            .unwrap();

        let valid_req = WikiMergeRequest {
            event_id: "a".repeat(64),
            pubkey: contrib_keys.public_key().to_hex(),
            destination: current_page.a_tag.clone(),
            destination_author: dest_keys.public_key().to_hex(),
            source_event_id: source_ev.id.to_hex(),
            base_version: Some(dest_ev.id.to_hex()),
            content: "Fix typo".to_string(),
            created_at: 1_750_000_000,
        };

        // 1. Valid signed kind:30818 source owned by destination author succeeds.
        let parsed = validate_merge_request_acceptance(
            &current_page,
            &valid_req,
            &source_ev,
            &dest_keys.public_key(),
        )
        .expect("valid merge request should pass validation");
        assert_eq!(parsed.title, "Bitcoin");

        // 2. Non-30818 source event (e.g., kind:1 note) MUST fail closed.
        let note_ev = EventBuilder::new(Kind::TextNote, "Impersonated note")
            .finalize(&contrib_keys)
            .unwrap();
        let mut req_for_note = valid_req.clone();
        req_for_note.source_event_id = note_ev.id.to_hex();
        assert!(
            validate_merge_request_acceptance(
                &current_page,
                &req_for_note,
                &note_ev,
                &dest_keys.public_key()
            )
            .is_err()
        );

        // 3. Kind 30818 missing required `d` tag (`parse_wiki_article` error) MUST fail closed.
        let malformed_wiki_ev =
            EventBuilder::new(Kind::Custom(KIND_WIKI_ARTICLE), "Missing d tag")
                .finalize(&contrib_keys)
                .unwrap();
        let mut req_malformed = valid_req.clone();
        req_malformed.source_event_id = malformed_wiki_ev.id.to_hex();
        assert!(
            validate_merge_request_acceptance(
                &current_page,
                &req_malformed,
                &malformed_wiki_ev,
                &dest_keys.public_key()
            )
            .is_err()
        );

        // 4. Tampered source event failing signature verification MUST fail closed.
        let mut tampered_source = source_ev.clone();
        tampered_source.content = "Tampered content".to_string();
        assert!(
            validate_merge_request_acceptance(
                &current_page,
                &valid_req,
                &tampered_source,
                &dest_keys.public_key()
            )
            .is_err()
        );

        // 5. Mismatched `source_event_id` MUST fail closed.
        let mut wrong_source_req = valid_req.clone();
        wrong_source_req.source_event_id = "f".repeat(64);
        assert!(
            validate_merge_request_acceptance(
                &current_page,
                &wrong_source_req,
                &source_ev,
                &dest_keys.public_key()
            )
            .is_err()
        );

        // 6. Active pubkey not owning `current_page` MUST fail closed.
        assert!(
            validate_merge_request_acceptance(
                &current_page,
                &valid_req,
                &source_ev,
                &other_keys.public_key()
            )
            .is_err()
        );

        // 7. Destination coordinate mismatch MUST fail closed.
        let mut wrong_dest_req = valid_req.clone();
        wrong_dest_req.destination =
            format!("{}:{}:other-slug", KIND_WIKI_ARTICLE, dest_keys.public_key().to_hex());
        assert!(
            validate_merge_request_acceptance(
                &current_page,
                &wrong_dest_req,
                &source_ev,
                &dest_keys.public_key()
            )
            .is_err()
        );
    }

    #[test]
    fn test_build_merge_request_tags_includes_optional_base_version() {
        let dest_keys = Keys::generate();
        let contrib_keys = Keys::generate();
        let base_ev = EventBuilder::new(Kind::Custom(KIND_WIKI_ARTICLE), "Base")
            .tags([Tag::identifier("nostr")])
            .finalize(&dest_keys)
            .unwrap();
        let fork_ev = EventBuilder::new(Kind::Custom(KIND_WIKI_ARTICLE), "Fork")
            .tags([Tag::identifier("nostr")])
            .finalize(&contrib_keys)
            .unwrap();
        let target_a = format!(
            "{}:{}:nostr",
            KIND_WIKI_ARTICLE,
            dest_keys.public_key().to_hex()
        );

        let tags = build_merge_request_tags(
            &target_a,
            dest_keys.public_key(),
            fork_ev.id,
            "wss://write.example.com",
            Some(base_ev.id),
            Some("wss://base.example.com"),
        );
        let mr_ev = EventBuilder::new(Kind::Custom(KIND_MERGE_REQUEST), "Please merge")
            .tags(tags)
            .finalize(&contrib_keys)
            .unwrap();
        let parsed = parse_merge_request(&mr_ev).expect("valid kind 818 merge request");
        assert_eq!(parsed.destination, target_a);
        assert_eq!(parsed.source_event_id, fork_ev.id.to_hex());
        assert_eq!(parsed.base_version.as_deref(), Some(base_ev.id.to_hex().as_str()));
    }
}
