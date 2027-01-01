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

use nostrblue_protocol::CompactSortExt;
use crate::stores::nostr_client::{self, FetchProfile, FetchTarget};
use crate::stores::relay;
use crate::utils::nkbip03::{
    parse_citation, Citation, KIND_EXTERNAL_WEB, KIND_HARDCOPY, KIND_INTERNAL_REF, KIND_PROMPT,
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

const CITATION_KINDS: [Kind; 4] = [
    Kind::Custom(KIND_INTERNAL_REF),
    Kind::Custom(KIND_EXTERNAL_WEB),
    Kind::Custom(KIND_HARDCOPY),
    Kind::Custom(KIND_PROMPT),
];

/// Strictly validate that `kind` is one of the four NKBIP-03 citation event kinds (`30..=33`).
pub fn is_valid_citation_kind(kind: Kind) -> bool {
    matches!(kind.as_u16(), 30..=33)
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
        all.sort_compact_by_key(|c| std::cmp::Reverse(c.event.created_at));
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
    if !is_valid_citation_kind(event.kind) {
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
    citations.sort_compact_by_key(|c| std::cmp::Reverse(c.event.created_at));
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
        .kinds(CITATION_KINDS)
        .author(pubkey)
        .limit(limit)
}

/// Single batched filter for recent public NKBIP-03 citations (`kinds 30..=33`).
pub fn recent_citations_filter(limit: usize) -> Filter {
    Filter::new().kinds(CITATION_KINDS).limit(limit)
}

/// Fetch recent public NKBIP-03 citations (`kinds 30..=33`) across relays and KB relays.
/// Works for logged-out and read-only users without requiring a signer.
pub async fn fetch_recent_citations(limit: usize) -> StdResult<CitationGroup, String> {
    let events = fetch_citation_events_with_kb(recent_citations_filter(limit)).await?;
    let citations: Vec<CachedCitation> = events.iter().filter_map(parse_citation_event).collect();
    cache_citations(&citations);
    let group = group_citations(citations);
    log::info!(
        "Fetched {} recent public citations (kinds 30..=33)",
        group.total_count()
    );
    Ok(group)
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
    let session_gen = crate::stores::auth_store::session_generation();
    let group = load_citations_by_author(pubkey_hex, limit).await?;
    // Only populate `USER_CITATIONS` when the fetched author is the active signed-in user
    // and the session has not switched/logged out mid-flight.
    if crate::stores::auth_store::session_current(session_gen)
        && crate::stores::auth_store::get_pubkey()
            .as_deref()
            .is_some_and(|me| me.eq_ignore_ascii_case(pubkey_hex))
    {
        *USER_CITATIONS.write() = group.clone();
        *CITATION_STORE_INITIALIZED.write() = true;
    }
    Ok(group)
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
    let mut legacy_coords: Vec<(String, PublicKey, u16, String, Vec<String>)> = Vec::new();

    for identifier in identifiers {
        if let Some(parsed) = parse_citation_identifier(identifier) {
            match parsed {
                CitationLookup::EventId(ev_id, hints) => {
                    if let Some(cached) = get_cached_citation(&ev_id.to_hex())
                        && is_valid_citation_kind(cached.event.kind)
                    {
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
                    hints,
                } => {
                    legacy_coords.push((identifier.clone(), pubkey, kind, d_tag, hints));
                }
            }
        }
    }

    // Batch fetch all missing event IDs in ONE `.ids(...).kinds(30..=33)` request!
    if !id_to_orig_keys.is_empty() {
        let missing_ids: Vec<EventId> = id_to_orig_keys.keys().copied().collect();
        let filter = Filter::new().ids(missing_ids).kinds(CITATION_KINDS);
        let mut fetched = fetch_citation_events_with_kb(filter.clone())
            .await
            .unwrap_or_default();
        fetched.retain(|ev| is_valid_citation_kind(ev.kind));

        // Connect `nevent` relay hints ephemerally (SSRF-guarded) when some IDs are still missing.
        let found_ids: HashSet<EventId> = fetched.iter().map(|e| e.id).collect();
        let still_missing: Vec<EventId> = id_to_orig_keys
            .keys()
            .copied()
            .filter(|id| !found_ids.contains(id))
            .collect();
        if !still_missing.is_empty()
            && !relay_hints.is_empty()
            && let Some(client) = nostr_client::get_client()
        {
            let hint_filter = Filter::new().ids(still_missing).kinds(CITATION_KINDS);
            let eph = relay::coverage::connect_ephemeral_relays_guarded(&client, &relay_hints).await;
            if !eph.connected.is_empty() {
                let targets: Vec<(RelayUrl, Vec<Filter>)> = eph
                    .connected
                    .iter()
                    .filter_map(|u| RelayUrl::parse(u).ok())
                    .map(|u| (u, vec![hint_filter.clone()]))
                    .collect();
                if !targets.is_empty()
                    && let Ok(extra) = nostr_client::fetch_with_client(
                        &client,
                        FetchTarget::Targeted(targets),
                        FetchProfile::Discovery,
                    )
                    .await
                {
                    fetched.extend(extra.into_iter().filter(|ev| is_valid_citation_kind(ev.kind)));
                }
            }
            eph.cleanup().await;
        }

        for ev in fetched {
            if !is_valid_citation_kind(ev.kind) {
                continue;
            }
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
    for (orig, pubkey, kind, d_tag, hints) in legacy_coords {
        if !matches!(kind, 30..=33) {
            continue;
        }
        let filter = Filter::new()
            .kind(Kind::Custom(kind))
            .author(pubkey)
            .identifier(&d_tag);
        let mut events = fetch_citation_events_with_kb(filter.clone())
            .await
            .unwrap_or_default();
        events.retain(|ev| is_valid_citation_kind(ev.kind));
        if events.is_empty()
            && !hints.is_empty()
            && let Some(client) = nostr_client::get_client()
        {
            let eph = relay::coverage::connect_ephemeral_relays_guarded(&client, &hints).await;
            if !eph.connected.is_empty() {
                let targets: Vec<(RelayUrl, Vec<Filter>)> = eph
                    .connected
                    .iter()
                    .filter_map(|u| RelayUrl::parse(u).ok())
                    .map(|u| (u, vec![filter.clone()]))
                    .collect();
                if !targets.is_empty()
                    && let Ok(extra) = nostr_client::fetch_with_client(
                        &client,
                        FetchTarget::Targeted(targets),
                        FetchProfile::Discovery,
                    )
                    .await
                {
                    events.extend(extra.into_iter().filter(|ev| is_valid_citation_kind(ev.kind)));
                }
            }
            eph.cleanup().await;
        }
        if let Some(ev) = events.iter().max_by_key(|e| e.created_at)
            && is_valid_citation_kind(ev.kind)
            && let Some(cit) = parse_citation_event(ev)
        {
            cache_citation(cit.clone());
            result_map.insert(orig, cit);
        }
    }

    Ok(result_map)
}

#[derive(Debug, PartialEq, Eq)]
enum CitationLookup {
    EventId(EventId, Vec<String>),
    LegacyCoordinate {
        pubkey: PublicKey,
        kind: u16,
        d_tag: String,
        hints: Vec<String>,
    },
}

fn parse_citation_identifier(identifier: &str) -> Option<CitationLookup> {
    let clean = identifier.trim().strip_prefix("nostr:").unwrap_or(identifier.trim());
    if clean.starts_with("nevent1")
        && let Ok(nev) = Nip19Event::from_bech32(clean)
    {
        if nev.kind.is_some_and(|k| !is_valid_citation_kind(k)) {
            return None;
        }
        let hints = nev.relays.into_iter().map(|r| r.to_string()).collect();
        return Some(CitationLookup::EventId(nev.event_id, hints));
    }
    if clean.starts_with("note1")
        && let Ok(Nip19::EventId(event_id)) = Nip19::from_bech32(clean)
    {
        return Some(CitationLookup::EventId(event_id, Vec::new()));
    }
    if clean.starts_with("naddr1")
        && let Ok(naddr) = Nip19Coordinate::from_bech32(clean)
    {
        if !is_valid_citation_kind(naddr.coordinate.kind) {
            return None;
        }
        let hints = naddr.relays.into_iter().map(|r| r.to_string()).collect();
        return Some(CitationLookup::LegacyCoordinate {
            pubkey: naddr.coordinate.public_key,
            kind: naddr.coordinate.kind.as_u16(),
            d_tag: naddr.coordinate.identifier,
            hints,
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

/// Pure case-insensitive search over a [`CitationGroup`] across titles, authors,
/// coordinates, URLs, DOIs, LLM metadata, and cited passages.
pub fn filter_citations_in_group(
    group: &CitationGroup,
    query: &str,
    limit: usize,
) -> Vec<CachedCitation> {
    let query_lower = query.trim().to_lowercase();
    if query_lower.is_empty() {
        return group.all().into_iter().take(limit).collect();
    }
    group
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
        .collect()
}

/// Filter already-loaded user citations (loading from relays if cache is empty).
pub async fn search_citations(
    query: &str,
    pubkey_hex: &str,
    limit: usize,
) -> StdResult<Vec<CachedCitation>, String> {
    let is_current_user = crate::stores::auth_store::get_pubkey()
        .as_deref()
        .is_some_and(|me| me.eq_ignore_ascii_case(pubkey_hex));
    let group = if is_current_user && *CITATION_STORE_INITIALIZED.peek() {
        USER_CITATIONS.peek().clone()
    } else if is_current_user {
        fetch_citations_by_author(pubkey_hex, 200).await?
    } else {
        load_citations_by_author(pubkey_hex, 200).await?
    };
    Ok(filter_citations_in_group(&group, query, limit))
}

async fn enqueue_and_warm_citation(builder: EventBuilder) -> StdResult<String, String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let expected_pk = nostr_client::get_cached_pubkey().ok();
    let event = crate::stores::publish_queue::enqueue_builder_for_session(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("citation".to_string()),
        expected_pk,
        session_gen,
        None,
    )
    .await
    .map_err(|e| format!("Failed to sign: {e}"))?;

    let write_relays = relay::get_write_relays();
    let nevent = encode_citation_nevent(&event, &write_relays);
    if let Some(mut parsed) = parse_citation_event(&event) {
        parsed.nevent = nevent.clone();
        parsed.seen_on = write_relays;
        cache_citation(parsed.clone());
        if crate::stores::auth_store::session_current(session_gen)
            && crate::stores::auth_store::get_pubkey()
                .as_deref()
                .is_some_and(|me| event.pubkey.to_hex().eq_ignore_ascii_case(me))
        {
            let mut group = USER_CITATIONS.peek().clone();
            match parsed.citation {
                Citation::Internal(_) => group.internal.insert(0, parsed),
                Citation::ExternalWeb(_) => group.external.insert(0, parsed),
                Citation::Hardcopy(_) => group.hardcopy.insert(0, parsed),
                Citation::Prompt(_) => group.prompt.insert(0, parsed),
            }
            *USER_CITATIONS.write() = group;
        }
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
    if !*nostr_client::HAS_SIGNER.peek() {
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
    if !*nostr_client::HAS_SIGNER.peek() {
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
    if !*nostr_client::HAS_SIGNER.peek() {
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
    if !*nostr_client::HAS_SIGNER.peek() {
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

    #[test]
    fn test_strict_citation_kind_enforcement_rejects_non_citation_events_and_identifiers() {
        assert!(is_valid_citation_kind(Kind::Custom(30)));
        assert!(is_valid_citation_kind(Kind::Custom(31)));
        assert!(is_valid_citation_kind(Kind::Custom(32)));
        assert!(is_valid_citation_kind(Kind::Custom(33)));
        assert!(!is_valid_citation_kind(Kind::TextNote));
        assert!(!is_valid_citation_kind(Kind::Custom(29)));
        assert!(!is_valid_citation_kind(Kind::Custom(34)));
        assert!(!is_valid_citation_kind(Kind::Custom(30023)));

        let keys = Keys::generate();
        let spoofed_note = EventBuilder::new(Kind::TextNote, "Not a citation")
            .tags([Tag::custom("u", vec!["https://example.com"])])
            .finalize(&keys)
            .unwrap();
        assert!(parse_citation_event(&spoofed_note).is_none());

        let valid_ext = EventBuilder::new(Kind::Custom(KIND_EXTERNAL_WEB), "Quoted passage")
            .tags([
                Tag::custom("u", vec!["https://example.com"]),
                Tag::custom("title", vec!["Example"]),
            ])
            .finalize(&keys)
            .unwrap();
        assert!(parse_citation_event(&valid_ext).is_some());

        // `nevent` explicitly carrying a non-citation kind (e.g. kind 1) is rejected upfront.
        let bad_nevent = Nip19Event::new(spoofed_note.id)
            .kind(Kind::TextNote)
            .to_bech32()
            .unwrap();
        assert_eq!(parse_citation_identifier(&bad_nevent), None);

        // `nevent` carrying kind 31 + relay hint is accepted and preserves relay hints.
        let good_nevent = Nip19Event::new(valid_ext.id)
            .kind(Kind::Custom(KIND_EXTERNAL_WEB))
            .relays([RelayUrl::parse("wss://kb.example.com").unwrap()])
            .to_bech32()
            .unwrap();
        assert_eq!(
            parse_citation_identifier(&good_nevent),
            Some(CitationLookup::EventId(
                valid_ext.id,
                vec!["wss://kb.example.com".to_string()],
            ))
        );

        // Legacy `naddr` carrying non-citation kind (e.g. 30023) is rejected.
        let bad_naddr = Nip19Coordinate::new(
            Coordinate::new(Kind::Custom(30023), keys.public_key()).identifier("slug"),
            vec![],
        )
        .to_bech32()
        .unwrap();
        assert_eq!(parse_citation_identifier(&bad_naddr), None);
    }

    #[test]
    fn test_recent_citations_filter_and_group_search() {
        let filter = recent_citations_filter(50);
        let kinds = filter.kinds.expect("kinds populated");
        assert_eq!(kinds.len(), 4);
        assert!(kinds.contains(&Kind::Custom(30)));
        assert!(kinds.contains(&Kind::Custom(31)));
        assert!(kinds.contains(&Kind::Custom(32)));
        assert!(kinds.contains(&Kind::Custom(33)));
        assert!(filter.authors.is_none());
        assert_eq!(filter.limit, Some(50));

        let mut ext_base = create_citation_base();
        ext_base.title = "Bitcoin Whitepaper".to_string();
        ext_base.author = "Satoshi Nakamoto".to_string();
        let c_ext = wrap_cached(
            create_test_event(KIND_EXTERNAL_WEB),
            Citation::ExternalWeb(ExternalWebCitation {
                base: ext_base,
                url: "https://bitcoin.org/bitcoin.pdf".to_string(),
                published_on: None,
                published_by: None,
                version: None,
                open_timestamp: None,
                location: None,
                geohash: None,
            }),
        );
        let mut book_base = create_citation_base();
        book_base.title = "Mastering Nostr".to_string();
        let c_book = wrap_cached(
            create_test_event(KIND_HARDCOPY),
            Citation::Hardcopy(HardcopyCitation {
                base: book_base,
                page_range: Some("12-20".to_string()),
                chapter_title: None,
                editor: None,
                published_on: None,
                published_by: None,
                published_in: None,
                doi: Some("10.1000/nostr".to_string()),
                version: None,
                location: None,
                geohash: None,
            }),
        );
        let group = group_citations(vec![c_ext, c_book]);
        let hits_url = filter_citations_in_group(&group, "bitcoin.pdf", 10);
        assert_eq!(hits_url.len(), 1);
        let hits_doi = filter_citations_in_group(&group, "10.1000/NOSTR", 10);
        assert_eq!(hits_doi.len(), 1);
        assert!(filter_citations_in_group(&group, "nonexistent", 10).is_empty());
        assert_eq!(filter_citations_in_group(&group, "", 10).len(), 2);
    }
}
