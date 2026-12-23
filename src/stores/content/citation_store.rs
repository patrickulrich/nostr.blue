//! Citation Store — NKBIP-03 Citations (Regular Kinds 30, 31, 32, 33)
//!
//! Citation types:
//! - Kind 30: Internal Nostr reference (`c` tag = `kind:pubkey:d` or `kind:pubkey:id` + optional relay)
//! - Kind 31: External web reference (`u` tag)
//! - Kind 32: Hardcopy (book/journal) reference (`page_range`, `published_by`, `doi`, etc.)
//! - Kind 33: Prompt / AI reference (`llm`, `version`, `u`, `summary`)
//!
//! Regular kinds `30–33` are immutable events addressed canonically by `nevent1…`
//! (never fake `d`-tag/`naddr` coordinates).
#![allow(dead_code)]

use crate::stores::nostr_client::{self, FetchProfile, FetchTarget};
use crate::stores::relay;
use crate::utils::nkbip03::{
    parse_citation, Citation, CitationType, KIND_EXTERNAL_WEB, KIND_HARDCOPY, KIND_INTERNAL_REF,
    KIND_PROMPT,
};
use crate::utils::nkbip06::generate_mime_tags;
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr::nips::nip19::{FromBech32, Nip19, Nip19Coordinate, Nip19Event, ToBech32};
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::time::Duration;

type StdResult<T, E> = std::result::Result<T, E>;

const CITATION_CACHE_SIZE: usize = 300;

/// RAII guard guaranteeing `LOADING_CITATIONS` resets on early return/cancel.
struct ResetCitationsLoading;
impl Drop for ResetCitationsLoading {
    fn drop(&mut self) {
        *LOADING_CITATIONS.write() = false;
    }
}

/// Convert Unix epoch seconds into an ISO 8601 UTC date string (`YYYY-MM-DD`).
/// Uses Howard Hinnant's civil-from-days algorithm with zero external clock dependencies.
pub fn format_iso_date_utc(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

/// Normalize a user-supplied internal citation reference (`naddr1…`, `nevent1…`, `note1…`,
/// or raw `kind:pubkey:id`) into NKBIP-03 `c` tag values (`[coord_or_ref, optional_relay]`).
pub fn normalize_internal_c_tag(raw: &str) -> Vec<String> {
    let trimmed = raw.trim().strip_prefix("nostr:").unwrap_or(raw.trim()).trim();
    if trimmed.starts_with("naddr1")
        && let Ok(naddr) = Nip19Coordinate::from_bech32(trimmed)
    {
        let coord = format!(
            "{}:{}:{}",
            naddr.coordinate.kind.as_u16(),
            naddr.coordinate.public_key.to_hex(),
            naddr.coordinate.identifier,
        );
        let mut out = vec![coord];
        if let Some(r) = naddr.relays.first() {
            out.push(r.to_string());
        }
        return out;
    }
    if trimmed.starts_with("nevent1")
        && let Ok(nev) = Nip19Event::from_bech32(trimmed)
    {
        let mut out = if let (Some(kind), Some(author)) = (nev.kind, nev.author) {
            vec![format!(
                "{}:{}:{}",
                kind.as_u16(),
                author.to_hex(),
                nev.event_id.to_hex()
            )]
        } else {
            vec![nev.event_id.to_hex()]
        };
        if let Some(r) = nev.relays.first() {
            out.push(r.to_string());
        }
        return out;
    }
    if trimmed.starts_with("note1")
        && let Ok(Nip19::EventId(ev_id)) = Nip19::from_bech32(trimmed)
    {
        return vec![ev_id.to_hex()];
    }
    vec![trimmed.to_string()]
}

fn encode_citation_nevent(event: &NostrEvent, relay_hints: &[String]) -> String {
    let mut nev = Nip19Event::new(event.id)
        .author(event.pubkey)
        .kind(event.kind);
    let relays: Vec<RelayUrl> = relay_hints
        .iter()
        .take(3)
        .filter_map(|r| RelayUrl::parse(r).ok())
        .collect();
    if !relays.is_empty() {
        nev = nev.relays(relays);
    }
    nev.to_bech32().unwrap_or_else(|_| event.id.to_hex())
}

/// Cached NKBIP-03 citation event (regular kind `30..=33`).
#[derive(Clone, Debug)]
pub struct CachedCitation {
    pub event: NostrEvent,
    pub citation: Citation,
    /// Canonical NIP-19 `nevent1…` identifier (with author, kind, and relay hints).
    pub nevent: String,
    /// Relays where this citation was observed or published.
    pub seen_on: Vec<String>,
}

impl PartialEq for CachedCitation {
    fn eq(&self, other: &Self) -> bool {
        self.event.id == other.event.id
    }
}

impl CachedCitation {
    /// Canonical NKBIP-03 citation identifier (`nevent1…` with hex fallback).
    pub fn identifier(&self) -> String {
        if !self.nevent.is_empty() {
            self.nevent.clone()
        } else {
            encode_citation_nevent(&self.event, &self.seen_on)
        }
    }
}

/// Citations grouped by NKBIP-03 kind (`30`, `31`, `32`, `33`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CitationGroup {
    pub internal: Vec<CachedCitation>,
    pub external: Vec<CachedCitation>,
    pub hardcopy: Vec<CachedCitation>,
    pub prompt: Vec<CachedCitation>,
}

impl CitationGroup {
    pub fn total_count(&self) -> usize {
        self.internal.len() + self.external.len() + self.hardcopy.len() + self.prompt.len()
    }

    pub fn all(&self) -> Vec<CachedCitation> {
        let mut all = Vec::with_capacity(self.total_count());
        all.extend(self.internal.clone());
        all.extend(self.external.clone());
        all.extend(self.hardcopy.clone());
        all.extend(self.prompt.clone());
        all.sort_by_key(|c| std::cmp::Reverse(c.event.created_at));
        all
    }
}

/// Citation cache keyed by lowercase hex event ID.
pub static CITATIONS_CACHE: std::sync::LazyLock<
    std::sync::Mutex<LruCache<String, CachedCitation>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(LruCache::new(
        NonZeroUsize::new(CITATION_CACHE_SIZE).unwrap(),
    ))
});

/// Signed-in user's citations grouped by type (cleared at logout).
pub static USER_CITATIONS: GlobalSignal<CitationGroup> = GlobalSignal::new(CitationGroup::default);
/// Loading state (not cleared at logout).
pub static LOADING_CITATIONS: GlobalSignal<bool> = GlobalSignal::new(|| false);
/// Store initialization flag (cleared at logout).
pub static CITATION_STORE_INITIALIZED: GlobalSignal<bool> = GlobalSignal::new(|| false);

pub fn get_cached_citation(event_id: &str) -> Option<CachedCitation> {
    CITATIONS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(&event_id.to_ascii_lowercase())
        .cloned()
}

pub fn cache_citation(citation: CachedCitation) {
    crate::stores::event_cache::ingest_event(&citation.event);
    CITATIONS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(citation.event.id.to_hex(), citation);
}

pub fn cache_citations(citations: &[CachedCitation]) {
    let mut cache = CITATIONS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for citation in citations {
        crate::stores::event_cache::ingest_event(&citation.event);
        cache.put(citation.event.id.to_hex(), citation.clone());
    }
}

pub fn get_all_cached_citations() -> Vec<CachedCitation> {
    let cache = CITATIONS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.iter().map(|(_, c)| c.clone()).collect()
}

pub fn clear_cache() {
    CITATIONS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    *USER_CITATIONS.write() = CitationGroup::default();
    *CITATION_STORE_INITIALIZED.write() = false;
}

/// Parse a NKBIP-03 regular event (`kind 30..=33`) into a [`CachedCitation`].
pub fn parse_citation_event(event: &NostrEvent) -> Option<CachedCitation> {
    let event_kind = event.kind.as_u16();
    if ![
        KIND_INTERNAL_REF,
        KIND_EXTERNAL_WEB,
        KIND_HARDCOPY,
        KIND_PROMPT,
    ]
    .contains(&event_kind)
    {
        return None;
    }
    let citation = parse_citation(event).ok()?;
    let seen_on = relay::hint_index::hints_for_event(&event.id);
    let nevent = encode_citation_nevent(event, &seen_on);
    Some(CachedCitation {
        event: event.clone(),
        citation,
        nevent,
        seen_on,
    })
}

pub fn group_citations(mut citations: Vec<CachedCitation>) -> CitationGroup {
    citations.sort_by_key(|c| std::cmp::Reverse(c.event.created_at));
    let mut seen = HashSet::new();
    let mut group = CitationGroup::default();
    for citation in citations {
        if !seen.insert(citation.event.id) {
            continue;
        }
        match citation.citation {
            Citation::Internal(_) => group.internal.push(citation),
            Citation::ExternalWeb(_) => group.external.push(citation),
            Citation::Hardcopy(_) => group.hardcopy.push(citation),
            Citation::Prompt(_) => group.prompt.push(citation),
        }
    }
    group
}

/// Single batched filter for all 4 NKBIP-03 citation kinds by an author.
pub fn citations_by_author_filter(pubkey: PublicKey, limit: usize) -> Filter {
    Filter::new()
        .kinds([
            Kind::Custom(KIND_INTERNAL_REF),
            Kind::Custom(KIND_EXTERNAL_WEB),
            Kind::Custom(KIND_HARDCOPY),
            Kind::Custom(KIND_PROMPT),
        ])
        .author(pubkey)
        .limit(limit)
}

/// Fetch citation events from DB + connected READ relays + `KNOWLEDGE_BASE` relays.
async fn fetch_citation_events_with_kb(filter: Filter) -> StdResult<Vec<NostrEvent>, String> {
    let mut combined = nostr_client::fetch_events_db_merge(filter.clone(), Duration::from_secs(10))
        .await
        .unwrap_or_default();

    if let Some(client) = nostr_client::get_client() {
        let kb_urls = relay::specialty::ensure_knowledge_relays_connected(
            &client,
            &[],
            Duration::from_secs(4),
        )
        .await;
        let targets: Vec<(RelayUrl, Vec<Filter>)> = kb_urls
            .into_iter()
            .map(|url| (url, vec![filter.clone()]))
            .collect();
        if !targets.is_empty()
            && let Ok(kb_evs) =
                nostr_client::fetch(FetchTarget::Targeted(targets), FetchProfile::Discovery).await
        {
            combined.extend(kb_evs);
        }
    }

    let mut seen = HashSet::new();
    combined.retain(|e| seen.insert(e.id));
    Ok(combined)
}

/// Fetch all citations by an author in a single batched 4-kind request.
pub async fn load_citations_by_author(
    pubkey_hex: &str,
    limit: usize,
) -> StdResult<CitationGroup, String> {
    let pubkey = PublicKey::from_hex(pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    *LOADING_CITATIONS.write() = true;
    let _reset = ResetCitationsLoading;

    let events = fetch_citation_events_with_kb(citations_by_author_filter(pubkey, limit)).await?;
    let citations: Vec<CachedCitation> = events.iter().filter_map(parse_citation_event).collect();
    cache_citations(&citations);
    let group = group_citations(citations);
    log::info!("Fetched {} total citations (single 4-kind batch)", group.total_count());
    Ok(group)
}

pub async fn fetch_citations_by_author(
    pubkey_hex: &str,
    limit: usize,
) -> StdResult<CitationGroup, String> {
    let group = load_citations_by_author(pubkey_hex, limit).await?;
    *USER_CITATIONS.write() = group.clone();
    *CITATION_STORE_INITIALIZED.write() = true;
    Ok(group)
}

pub async fn fetch_citations_by_type(
    pubkey_hex: &str,
    citation_type: CitationType,
    limit: usize,
) -> StdResult<Vec<CachedCitation>, String> {
    let pubkey = PublicKey::from_hex(pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let kind = match citation_type {
        CitationType::Internal => KIND_INTERNAL_REF,
        CitationType::ExternalWeb => KIND_EXTERNAL_WEB,
        CitationType::Hardcopy => KIND_HARDCOPY,
        CitationType::Prompt => KIND_PROMPT,
    };
    *LOADING_CITATIONS.write() = true;
    let _reset = ResetCitationsLoading;

    let filter = Filter::new()
        .kind(Kind::Custom(kind))
        .author(pubkey)
        .limit(limit);
    let events = fetch_citation_events_with_kb(filter).await?;
    let citations: Vec<CachedCitation> = events.iter().filter_map(parse_citation_event).collect();
    cache_citations(&citations);
    Ok(citations)
}

/// Batch-fetch multiple citations by NIP-19 identifiers (`nevent1…`, `note1…`, hex, or legacy `naddr1…`).
pub async fn fetch_citations_by_identifiers(
    identifiers: &[String],
) -> StdResult<HashMap<String, CachedCitation>, String> {
    let mut result_map = HashMap::new();
    if identifiers.is_empty() {
        return Ok(result_map);
    }

    let mut id_to_orig_keys: HashMap<EventId, Vec<String>> = HashMap::new();
    let mut relay_hints: Vec<String> = Vec::new();
    let mut legacy_coords: Vec<(String, PublicKey, u16, String)> = Vec::new();

    for identifier in identifiers {
        if let Some(parsed) = parse_citation_identifier(identifier) {
            match parsed {
                CitationLookup::EventId(ev_id, hints) => {
                    if let Some(cached) = get_cached_citation(&ev_id.to_hex()) {
                        result_map.insert(identifier.clone(), cached);
                        continue;
                    }
                    id_to_orig_keys
                        .entry(ev_id)
                        .or_default()
                        .push(identifier.clone());
                    for h in hints {
                        if !relay_hints.contains(&h) {
                            relay_hints.push(h);
                        }
                    }
                }
                CitationLookup::LegacyCoordinate {
                    pubkey,
                    kind,
                    d_tag,
                } => {
                    legacy_coords.push((identifier.clone(), pubkey, kind, d_tag));
                }
            }
        }
    }

    // Batch fetch all missing event IDs in ONE `.ids(...)` request!
    if !id_to_orig_keys.is_empty() {
        let missing_ids: Vec<EventId> = id_to_orig_keys.keys().copied().collect();
        let filter = Filter::new().ids(missing_ids);
        let mut fetched = fetch_citation_events_with_kb(filter.clone())
            .await
            .unwrap_or_default();

        // Also query any `nevent` relay hints directly if some IDs are still missing.
        let found_ids: HashSet<EventId> = fetched.iter().map(|e| e.id).collect();
        let still_missing: Vec<EventId> = id_to_orig_keys
            .keys()
            .copied()
            .filter(|id| !found_ids.contains(id))
            .collect();
        if !still_missing.is_empty() && !relay_hints.is_empty() {
            let hint_filter = Filter::new().ids(still_missing);
            let targets: Vec<(RelayUrl, Vec<Filter>)> = relay_hints
                .iter()
                .filter_map(|u| RelayUrl::parse(u).ok())
                .map(|u| (u, vec![hint_filter.clone()]))
                .collect();
            if !targets.is_empty()
                && let Ok(extra) =
                    nostr_client::fetch(FetchTarget::Targeted(targets), FetchProfile::Discovery)
                        .await
            {
                fetched.extend(extra);
            }
        }

        for ev in fetched {
            if let Some(cit) = parse_citation_event(&ev) {
                cache_citation(cit.clone());
                if let Some(keys) = id_to_orig_keys.get(&ev.id) {
                    for k in keys {
                        result_map.insert(k.clone(), cit.clone());
                    }
                }
            }
        }
    }

    // Best-effort read-only fallback for older documents that cited legacy `naddr1…` strings.
    for (orig, pubkey, kind, d_tag) in legacy_coords {
        let filter = Filter::new()
            .kind(Kind::Custom(kind))
            .author(pubkey)
            .identifier(&d_tag);
        if let Ok(events) = fetch_citation_events_with_kb(filter).await
            && let Some(ev) = events.iter().max_by_key(|e| e.created_at)
            && let Some(cit) = parse_citation_event(ev)
        {
            cache_citation(cit.clone());
            result_map.insert(orig, cit);
        }
    }

    Ok(result_map)
}

enum CitationLookup {
    EventId(EventId, Vec<String>),
    LegacyCoordinate {
        pubkey: PublicKey,
        kind: u16,
        d_tag: String,
    },
}

fn parse_citation_identifier(identifier: &str) -> Option<CitationLookup> {
    let clean = identifier.trim().strip_prefix("nostr:").unwrap_or(identifier.trim());
    if clean.starts_with("nevent1")
        && let Ok(nev) = Nip19Event::from_bech32(clean)
    {
        let hints = nev.relays.into_iter().map(|r| r.to_string()).collect();
        return Some(CitationLookup::EventId(nev.event_id, hints));
    }
    if clean.starts_with("note1")
        && let Ok(Nip19::EventId(event_id)) = Nip19::from_bech32(clean)
    {
        return Some(CitationLookup::EventId(event_id, Vec::new()));
    }
    if clean.starts_with("naddr1")
        && let Ok(coord) = Coordinate::from_bech32(clean)
    {
        return Some(CitationLookup::LegacyCoordinate {
            pubkey: coord.public_key,
            kind: coord.kind.as_u16(),
            d_tag: coord.identifier,
        });
    }
    if clean.len() == 64
        && clean.chars().all(|c| c.is_ascii_hexdigit())
        && let Ok(event_id) = EventId::from_hex(clean)
    {
        return Some(CitationLookup::EventId(event_id, Vec::new()));
    }
    None
}

/// Filter already-loaded user citations (loading from relays if cache is empty).
pub async fn search_citations(
    query: &str,
    pubkey_hex: &str,
    limit: usize,
) -> StdResult<Vec<CachedCitation>, String> {
    let query_lower = query.trim().to_lowercase();
    let group = if *CITATION_STORE_INITIALIZED.peek() {
        USER_CITATIONS.peek().clone()
    } else {
        fetch_citations_by_author(pubkey_hex, 200).await?
    };
    let matching: Vec<CachedCitation> = group
        .all()
        .into_iter()
        .filter(|c| match &c.citation {
            Citation::Internal(i) => {
                i.base.title.to_lowercase().contains(&query_lower)
                    || i.base.author.to_lowercase().contains(&query_lower)
                    || i.coordinate.to_lowercase().contains(&query_lower)
                    || i.base.content.to_lowercase().contains(&query_lower)
            }
            Citation::ExternalWeb(e) => {
                e.base.title.to_lowercase().contains(&query_lower)
                    || e.base.author.to_lowercase().contains(&query_lower)
                    || e.url.to_lowercase().contains(&query_lower)
                    || e.base.content.to_lowercase().contains(&query_lower)
            }
            Citation::Hardcopy(h) => {
                h.base.title.to_lowercase().contains(&query_lower)
                    || h.base.author.to_lowercase().contains(&query_lower)
                    || h.doi
                        .as_deref()
                        .is_some_and(|d| d.to_lowercase().contains(&query_lower))
                    || h.base.content.to_lowercase().contains(&query_lower)
            }
            Citation::Prompt(p) => {
                p.llm.to_lowercase().contains(&query_lower)
                    || p.base.title.to_lowercase().contains(&query_lower)
                    || p.version
                        .as_deref()
                        .is_some_and(|v| v.to_lowercase().contains(&query_lower))
                    || p.base
                        .summary
                        .as_deref()
                        .is_some_and(|s| s.to_lowercase().contains(&query_lower))
                    || p.base.content.to_lowercase().contains(&query_lower)
            }
        })
        .take(limit)
        .collect();
    Ok(matching)
}

async fn enqueue_and_warm_citation(builder: EventBuilder) -> StdResult<String, String> {
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("citation".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to sign: {e}"))?;

    let write_relays = relay::get_write_relays();
    let nevent = encode_citation_nevent(&event, &write_relays);
    if let Some(mut parsed) = parse_citation_event(&event) {
        parsed.nevent = nevent.clone();
        parsed.seen_on = write_relays;
        cache_citation(parsed.clone());
        let mut group = USER_CITATIONS.peek().clone();
        match parsed.citation {
            Citation::Internal(_) => group.internal.insert(0, parsed),
            Citation::ExternalWeb(_) => group.external.insert(0, parsed),
            Citation::Hardcopy(_) => group.hardcopy.insert(0, parsed),
            Citation::Prompt(_) => group.prompt.insert(0, parsed),
        }
        *USER_CITATIONS.write() = group;
    }
    Ok(nevent)
}

fn today_iso_date() -> String {
    format_iso_date_utc(crate::platform::timestamp::now_secs())
}

/// Publish an internal Nostr citation (`kind 30`, regular event → returns canonical `nevent1…`).
pub async fn publish_internal_citation(
    cited_address: &str,
    cited_text: &str,
    title: Option<&str>,
    author: Option<&str>,
) -> StdResult<String, String> {
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let c_values = normalize_internal_c_tag(cited_address);
    let mut tags: Vec<Tag> = vec![
        Tag::custom("c", c_values),
        Tag::custom("accessed_on", vec![today_iso_date()]),
        Tag::custom("alt", vec!["Internal Nostr citation (NKBIP-03)".to_string()]),
    ];
    if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("title", vec![t.to_string()]));
    }
    if let Some(a) = author.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("author", vec![a.to_string()]));
    }
    tags.extend(generate_mime_tags(KIND_INTERNAL_REF));
    let builder = EventBuilder::new(Kind::Custom(KIND_INTERNAL_REF), cited_text).tags(tags);
    enqueue_and_warm_citation(builder).await
}

/// Publish an external web citation (`kind 31`, regular event → returns canonical `nevent1…`).
pub async fn publish_external_citation(
    url: &str,
    cited_text: &str,
    title: Option<&str>,
    author: Option<&str>,
) -> StdResult<String, String> {
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let mut tags: Vec<Tag> = vec![
        Tag::custom("u", vec![url.trim().to_string()]),
        Tag::custom("accessed_on", vec![today_iso_date()]),
        Tag::custom("alt", vec!["External web citation (NKBIP-03)".to_string()]),
    ];
    if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("title", vec![t.to_string()]));
    }
    if let Some(a) = author.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("author", vec![a.to_string()]));
    }
    tags.extend(generate_mime_tags(KIND_EXTERNAL_WEB));
    let builder = EventBuilder::new(Kind::Custom(KIND_EXTERNAL_WEB), cited_text).tags(tags);
    enqueue_and_warm_citation(builder).await
}

/// Publish a hardcopy citation (`kind 32`, regular event → returns canonical `nevent1…`).
pub async fn publish_hardcopy_citation(
    title: &str,
    author: &str,
    cited_text: &str,
    page_range: Option<&str>,
    publisher: Option<&str>,
    doi: Option<&str>,
) -> StdResult<String, String> {
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let mut tags: Vec<Tag> = vec![
        Tag::custom("title", vec![title.trim().to_string()]),
        Tag::custom("author", vec![author.trim().to_string()]),
        Tag::custom("accessed_on", vec![today_iso_date()]),
        Tag::custom("alt", vec!["Hardcopy citation (NKBIP-03)".to_string()]),
    ];
    if let Some(p) = page_range.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("page_range", vec![p.to_string()]));
    }
    if let Some(pub_) = publisher.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("published_by", vec![pub_.to_string()]));
    }
    if let Some(d) = doi.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("doi", vec![d.to_string()]));
    }
    tags.extend(generate_mime_tags(KIND_HARDCOPY));
    let builder = EventBuilder::new(Kind::Custom(KIND_HARDCOPY), cited_text).tags(tags);
    enqueue_and_warm_citation(builder).await
}

/// Publish a prompt/AI citation (`kind 33`, regular event → returns canonical `nevent1…`).
#[allow(clippy::too_many_arguments)]
pub async fn publish_prompt_citation(
    llm: &str,
    version: Option<&str>,
    cited_text: &str,
    conversation_summary: Option<&str>,
    url: Option<&str>,
    title: Option<&str>,
    author: Option<&str>,
) -> StdResult<String, String> {
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let mut tags: Vec<Tag> = vec![
        Tag::custom("llm", vec![llm.trim().to_string()]),
        Tag::custom("accessed_on", vec![today_iso_date()]),
        Tag::custom("alt", vec!["AI prompt citation (NKBIP-03)".to_string()]),
    ];
    if let Some(v) = version.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("version", vec![v.to_string()]));
    }
    if let Some(s) = conversation_summary.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("summary", vec![s.to_string()]));
    }
    if let Some(u) = url.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("u", vec![u.to_string()]));
    }
    if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("title", vec![t.to_string()]));
    }
    if let Some(a) = author.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("author", vec![a.to_string()]));
    }
    tags.extend(generate_mime_tags(KIND_PROMPT));
    let builder = EventBuilder::new(Kind::Custom(KIND_PROMPT), cited_text).tags(tags);
    enqueue_and_warm_citation(builder).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::nkbip03::{
        CitationBase, ExternalWebCitation, HardcopyCitation, InternalCitation, PromptCitation,
    };

    fn create_test_event(kind: u16) -> NostrEvent {
        let keys = Keys::generate();
        EventBuilder::new(Kind::Custom(kind), "test content")
            .finalize(&keys)
            .unwrap()
    }

    fn create_citation_base() -> CitationBase {
        CitationBase {
            event_id: "abc123".to_string(),
            pubkey: "0".repeat(64),
            title: "Test Citation".to_string(),
            author: "Test Author".to_string(),
            content: "Test content".to_string(),
            accessed_on: Some("2026-10-30".to_string()),
            summary: None,
            created_at: 1_234_567_890,
        }
    }

    fn wrap_cached(event: NostrEvent, citation: Citation) -> CachedCitation {
        let nevent = encode_citation_nevent(&event, &[]);
        CachedCitation {
            event,
            citation,
            nevent,
            seen_on: Vec::new(),
        }
    }

    #[test]
    fn test_format_iso_date_utc() {
        assert_eq!(format_iso_date_utc(0), "1970-01-01");
        assert_eq!(format_iso_date_utc(1_700_000_000), "2023-11-14");
        assert_eq!(format_iso_date_utc(1_767_225_600), "2026-01-01");
    }

    #[test]
    fn test_normalize_internal_c_tag_naddr() {
        let keys = Keys::generate();
        let coord = Coordinate::new(Kind::Custom(30041), keys.public_key()).identifier("ch-1");
        let naddr = Nip19Coordinate::new(
            coord,
            vec![RelayUrl::parse("wss://thecitadel.nostr1.com").unwrap()],
        )
        .to_bech32()
        .unwrap();
        let c_vals = normalize_internal_c_tag(&naddr);
        assert_eq!(c_vals.len(), 2);
        assert_eq!(c_vals[0], format!("30041:{}:ch-1", keys.public_key().to_hex()));
        assert_eq!(c_vals[1], "wss://thecitadel.nostr1.com");
    }

    #[test]
    fn test_group_citations_by_type() {
        let c1 = wrap_cached(
            create_test_event(KIND_INTERNAL_REF),
            Citation::Internal(InternalCitation {
                base: create_citation_base(),
                coordinate: "30041:pubkey:ch-1".to_string(),
                relay_hint: None,
                published_on: None,
                location: None,
                geohash: None,
            }),
        );
        let c2 = wrap_cached(
            create_test_event(KIND_EXTERNAL_WEB),
            Citation::ExternalWeb(ExternalWebCitation {
                base: create_citation_base(),
                url: "https://example.com".to_string(),
                published_on: None,
                published_by: None,
                version: None,
                open_timestamp: None,
                location: None,
                geohash: None,
            }),
        );
        let c3 = wrap_cached(
            create_test_event(KIND_HARDCOPY),
            Citation::Hardcopy(HardcopyCitation {
                base: create_citation_base(),
                page_range: Some("1-10".to_string()),
                chapter_title: None,
                editor: None,
                published_on: None,
                published_by: Some("Test Publisher".to_string()),
                published_in: None,
                doi: None,
                version: None,
                location: None,
                geohash: None,
            }),
        );
        let c4 = wrap_cached(
            create_test_event(KIND_PROMPT),
            Citation::Prompt(PromptCitation {
                base: create_citation_base(),
                llm: "Claude".to_string(),
                version: Some("4".to_string()),
                url: None,
            }),
        );
        assert!(c1.identifier().starts_with("nevent1"));
        let group = group_citations(vec![c1, c2, c3, c4]);
        assert_eq!(group.internal.len(), 1);
        assert_eq!(group.external.len(), 1);
        assert_eq!(group.hardcopy.len(), 1);
        assert_eq!(group.prompt.len(), 1);
        assert_eq!(group.total_count(), 4);
    }
}
