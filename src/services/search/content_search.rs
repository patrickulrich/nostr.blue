use nostrblue_protocol::CompactSortExt;
use super::brainstorm_observer;
use super::engagement_fetch::{self, EngagementData};
use super::local_search;
use super::query_parser::{self, ParsedSearchQuery, SearchRelayDialect, SearchType, WotSort};
use super::search_relays::get_connected_search_relays;
use crate::stores::nostr_client::{ensure_relays_ready, stream_events_from, NOSTR_CLIENT};
use crate::stores::profiles::PROFILE_CACHE;
use crate::stores::relay::{self, nip11_info};
use crate::stores::subscription_manager::SubTarget;
use crate::utils::debounced_collector::DebouncedCollector;
use crate::utils::video_kinds::all_video_kinds;
use dioxus::prelude::ReadableExt;
use nostr::filter::MatchEventOptions;
use nostr_sdk::prelude::*;
use nostrblue_protocol::anti_spam::DuplicateSpamWindow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct ContentSearchResult {
    pub event: Event,
    pub is_from_contact: bool,
    pub relevance: u32,
    /// 0-based arrival position from a Web-of-Trust search relay (e.g. Brainstorm).
    pub server_rank: Option<usize>,
    /// True when this hit was returned (or confirmed) by a WoT search relay.
    pub source_is_wot: bool,
    pub engagement: Option<EngagementData>,
}

impl PartialEq for ContentSearchResult {
    fn eq(&self, other: &Self) -> bool {
        self.event.id == other.event.id
    }
}
impl Eq for ContentSearchResult {}

/// Options controlling NIP-50 Web-of-Trust search behavior.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContentSearchOptions {
    pub sort: WotSort,
    pub include_spam: bool,
}

impl Default for ContentSearchOptions {
    fn default() -> Self {
        Self {
            sort: WotSort::Rank,
            include_spam: false,
        }
    }
}

/// Sentinel error: no NIP-50 search relays are reachable and the query
/// requires full-text search (hashtag `#t` queries do not — they fall back to
/// the general pool). The route renders this as an actionable banner.
pub const ERR_SEARCH_RELAYS_UNREACHABLE: &str = "__search_relays_unreachable__";

/// Timeout for NIP-50 search relay streams (progressive batches arrive via
/// `DebouncedCollector` as soon as fast relays respond; 14s gives slower
/// indexed relays room to complete before closing).
const NIP50_STREAM_TIMEOUT: Duration = Duration::from_secs(14);

/// Strictly verify that a relay-returned event matches the requested NIP-33
/// coordinate `(kind, pubkey, d)` before surfacing or routing to it.
pub fn verify_coordinate_event(event: &Event, coordinate: &Coordinate) -> bool {
    if event.kind != coordinate.kind || event.pubkey != coordinate.public_key {
        return false;
    }
    if coordinate.kind.is_addressable() {
        event.tags.identifier().as_deref().unwrap_or("") == coordinate.identifier.as_str()
    } else {
        true
    }
}

/// Resolve an `naddr` coordinate via relays, strictly verifying that any returned
/// event matches `(kind, pubkey, d)` before returning it.
pub async fn resolve_naddr_verified(
    coordinate: &Coordinate,
    relay_hints: &[String],
) -> std::result::Result<Option<Event>, String> {
    let fetched = crate::stores::nostr_client::fetch_event_by_coordinate_with_relays(
        coordinate.kind.as_u16(),
        coordinate.public_key.to_hex(),
        coordinate.identifier.clone(),
        relay_hints.to_vec(),
    )
    .await?;
    Ok(fetched.filter(|ev| verify_coordinate_event(ev, coordinate)))
}

/// Monotonically decreasing relevance bonus for 0-based WoT relay rank positions.
fn wot_content_bonus(rank: usize) -> u32 {
    5_000u32
        .saturating_sub((rank as u32).saturating_mul(25))
        .max(100)
}

/// Structural filter check compensating for `verify_subscriptions(false)` on
/// search relays: validates `kinds`, `authors`, `since`, `until`, and `#t`
/// tags while relaxing NIP-50 `search` text matching so relay-side stemming,
/// synonyms, and Brainstorm extensions (`observer:`, `sort:`, etc.) pass.
fn matches_filter_structurally(filter: &Filter, event: &Event) -> bool {
    filter.match_event(event, MatchEventOptions::new().nip50(false))
}

/// Where a search filter is streamed from: targeted relays when any are
/// provided, otherwise pool-auto (used for `#t` / structured fallback).
fn search_stream_target(search_urls: &[String], filter: Filter) -> SubTarget {
    if search_urls.is_empty() {
        SubTarget::Auto(filter)
    } else {
        SubTarget::Targeted(
            search_urls
                .iter()
                .filter_map(|url| RelayUrl::parse(url).ok())
                .map(|url| (url, vec![filter.clone()]))
                .collect(),
        )
    }
}

/// Resolve `from:name` author references against `PROFILE_CACHE`
/// (name/display_name, case-insensitive substring).
///
/// Returns (resolved pubkeys, unresolved names) — the latter feeds the
/// "unknown author" query chip.
pub fn resolve_author_names(names: &[String]) -> (Vec<PublicKey>, Vec<String>) {
    let mut resolved = Vec::new();
    let mut unresolved = Vec::new();
    let cache = PROFILE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for name in names {
        let needle = name.to_lowercase();
        let mut hit: Option<PublicKey> = None;
        for (pubkey_str, profile) in cache.iter() {
            let name_match = profile
                .name
                .as_ref()
                .map(|n| n.to_lowercase().contains(&needle))
                .unwrap_or(false);
            let display_match = profile
                .display_name
                .as_ref()
                .map(|d| d.to_lowercase().contains(&needle))
                .unwrap_or(false);
            if (name_match || display_match)
                && let Ok(pk) = PublicKey::from_hex(pubkey_str)
            {
                hit = Some(pk);
                break;
            }
        }
        match hit {
            Some(pk) => resolved.push(pk),
            None => unresolved.push(name.clone()),
        }
    }
    (resolved, unresolved)
}

/// Kinds searched per search tab (used when the query has no `kind:` op).
pub fn tab_default_kinds(tab: &str) -> Vec<Kind> {
    match tab {
        "articles" => vec![Kind::LongFormTextNote],
        "events" => vec![
            Kind::Custom(nostrblue_protocol::nip52::KIND_DATE_CALENDAR_EVENT),
            Kind::Custom(nostrblue_protocol::nip52::KIND_TIME_CALENDAR_EVENT),
            Kind::Custom(nostrblue_protocol::nip52::KIND_CALENDAR),
        ],
        "photos" => vec![Kind::Custom(20), Kind::Custom(21), Kind::Custom(22)],
        "videos" => all_video_kinds(),
        _ => vec![Kind::TextNote],
    }
}

/// What a search has found so far: deduplicated by event id with WoT rank
/// upgrade support (if a local hit or faster generic relay emits an event
/// first, a subsequent WoT relay hit upgrades its `server_rank` &
/// `source_is_wot`), and a single hoisted `DuplicateSpamWindow` across the
/// entire search batch so cross-event duplicate spam is caught.
#[derive(Clone)]
struct Accumulator {
    index_by_id: Rc<RefCell<HashMap<EventId, usize>>>,
    results: Rc<RefCell<Vec<ContentSearchResult>>>,
    spam_window: Rc<RefCell<DuplicateSpamWindow>>,
    wot_rank_counter: Rc<RefCell<usize>>,
}

impl Accumulator {
    fn new() -> Self {
        Self {
            index_by_id: Rc::new(RefCell::new(HashMap::new())),
            results: Rc::new(RefCell::new(Vec::new())),
            spam_window: Rc::new(RefCell::new(DuplicateSpamWindow::new(16))),
            wot_rank_counter: Rc::new(RefCell::new(0)),
        }
    }

    /// What the local database had: recorded and emitted at once.
    fn add_local(&self, local: Vec<ContentSearchResult>, on_batch: OnBatch<'static>) {
        {
            let mut all = self.results.borrow_mut();
            let mut index = self.index_by_id.borrow_mut();
            for result in local {
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    index.entry(result.event.id)
                {
                    let pos = all.len();
                    entry.insert(pos);
                    all.push(result);
                }
            }
        }
        if !self.results.borrow().is_empty() {
            (on_batch.borrow_mut())(self.results.borrow().clone());
        }
    }

    fn ingest_batch(
        &self,
        events: &[Event],
        is_wot: bool,
        contact_pubkeys: &[PublicKey],
        text_query: &str,
    ) -> Vec<ContentSearchResult> {
        let mut newly_added = Vec::new();
        let mut all = self.results.borrow_mut();
        let mut index = self.index_by_id.borrow_mut();
        let mut spam = self.spam_window.borrow_mut();
        let mut rank_counter = self.wot_rank_counter.borrow_mut();

        for event in events {
            if let Some(&pos) = index.get(&event.id) {
                if is_wot
                    && let Some(existing) = all.get_mut(pos)
                    && existing.server_rank.is_none()
                {
                    let rank = *rank_counter;
                    *rank_counter = rank_counter.saturating_add(1);
                    existing.server_rank = Some(rank);
                    existing.source_is_wot = true;
                    existing.relevance =
                        existing.relevance.saturating_add(wot_content_bonus(rank));
                }
                continue;
            }
            let is_from_contact = contact_pubkeys.contains(&event.pubkey);
            let server_rank = if is_wot {
                let rank = *rank_counter;
                *rank_counter = rank_counter.saturating_add(1);
                Some(rank)
            } else {
                None
            };
            let base = calculate_relevance(event, text_query, is_from_contact, &mut spam);
            let relevance = match server_rank {
                Some(rank) => base.saturating_add(wot_content_bonus(rank)),
                None => base,
            };
            let item = ContentSearchResult {
                event: event.clone(),
                is_from_contact,
                relevance,
                server_rank,
                source_is_wot: is_wot,
                engagement: None,
            };
            let pos = all.len();
            index.insert(event.id, pos);
            all.push(item.clone());
            newly_added.push(item);
        }
        newly_added
    }

    /// Stream every filter in `filters` from `relay_urls`, structurally
    /// validating events against each filter (plus client-side query predicates)
    /// and capping admitted events to `limit` per filter. Returns total admitted events.
    #[allow(clippy::too_many_arguments)]
    async fn stream_group(
        &self,
        client: &Client,
        relay_urls: &[String],
        filters: &[Filter],
        parsed: &ParsedSearchQuery,
        is_wot: bool,
        text: &str,
        contact_pubkeys: &[PublicKey],
        limit: usize,
        on_batch: OnBatch<'static>,
    ) -> usize {
        let mut admitted_total = 0usize;
        for filter in filters {
            let target = search_stream_target(relay_urls, filter.clone());
            let collector = DebouncedCollector::<Event>::new(120);
            let contacts = contact_pubkeys.to_vec();
            let text_owned = text.to_string();
            let filter_check = filter.clone();
            let parsed_check = parsed.clone();
            let filter_admitted = Rc::new(RefCell::new(0usize));
            let filter_admitted_cb = filter_admitted.clone();

            let streamed =
                stream_events_from(client, target, NIP50_STREAM_TIMEOUT, |_, event| {
                    if *filter_admitted_cb.borrow() >= limit {
                        return;
                    }
                    if !matches_filter_structurally(&filter_check, &event) {
                        return;
                    }
                    if !local_search::event_matches_query_predicates(&event, &parsed_check) {
                        return;
                    }
                    *filter_admitted_cb.borrow_mut() += 1;

                    let acc = self.clone();
                    let batch_cb = on_batch.clone();
                    let contacts = contacts.clone();
                    let text_s = text_owned.clone();
                    collector.extend([event], move |batch: Vec<Event>| {
                        let converted = acc.ingest_batch(&batch, is_wot, &contacts, &text_s);
                        if !converted.is_empty() {
                            (batch_cb.borrow_mut())(converted);
                        }
                    });
                })
                .await;

            admitted_total += *filter_admitted.borrow();
            match streamed {
                Ok(_) => {
                    let tail = collector.drain();
                    let converted = self.ingest_batch(&tail, is_wot, contact_pubkeys, text);
                    if !converted.is_empty() {
                        (on_batch.borrow_mut())(converted);
                    }
                }
                Err(e) => {
                    log::warn!("Search stream failed: {e}");
                }
            }
        }
        admitted_total
    }

    fn finish(&self) -> Vec<ContentSearchResult> {
        self.results.borrow().clone()
    }
}

/// Where a search's batches go as they arrive.
type OnBatch<'a> = Rc<RefCell<dyn FnMut(Vec<ContentSearchResult>) + 'a>>;

/// Partition connected search relays into WoT observer-capable relays and
/// standard NIP-50 relays while preserving order.
fn split_search_relays(search_urls: &[String]) -> (Vec<String>, Vec<String>) {
    let mut wot = Vec::new();
    let mut generic = Vec::new();
    for url in search_urls {
        if nip11_info::supports_wot_observer(url) {
            wot.push(url.clone());
        } else {
            generic.push(url.clone());
        }
    }
    (wot, generic)
}

/// Execute the relay leg for a parsed search query across connected search
/// relays using per-relay NIP-50 dialects:
/// - **Default search relays** (`!is_search_relays_user_configured()`): query
///   WoT relay(s) first when Brainstorm WoT is enabled; fall back to standard
///   search relays automatically if WoT yields 0 hits or is disabled.
/// - **User-configured search relays** (`is_search_relays_user_configured()`):
///   query strictly the user's configured relays concurrently, pairing WoT
///   dialect filters only with WoT-capable relays and clean NIP-50 filters with
///   standard relays, upgrading `server_rank` whenever a WoT relay confirms a hit.
#[allow(clippy::too_many_arguments)]
async fn run_dialect_search_stream(
    found: &Accumulator,
    client: &Client,
    parsed: &ParsedSearchQuery,
    tab_kinds: &[Kind],
    limit: usize,
    options: ContentSearchOptions,
    search_urls: &[String],
    allow_pool_fallback: bool,
    contact_pubkeys: &[PublicKey],
    on_batch: OnBatch<'static>,
) {
    let (wot_urls, generic_urls) = split_search_relays(search_urls);
    let user_configured = relay::is_search_relays_user_configured();
    let brainstorm_enabled = brainstorm_observer::is_brainstorm_wot_enabled();

    let need_wot = !wot_urls.is_empty() && (brainstorm_enabled || user_configured);
    let wot_filters = if need_wot {
        let obs = brainstorm_observer::resolve_effective_observer(true).await;
        let dialect = SearchRelayDialect::BrainstormWot {
            observer_hex: Some(obs.observer_hex().to_string()),
            sort: options.sort,
            min_rank: None,
            include_spam: options.include_spam,
        };
        query_parser::build_search_filters_for_dialect(
            parsed,
            limit,
            Some(tab_kinds.to_vec()),
            &dialect,
        )
    } else {
        Vec::new()
    };

    let std_filters = query_parser::build_search_filters_for_dialect(
        parsed,
        limit,
        Some(tab_kinds.to_vec()),
        &SearchRelayDialect::StandardNip50,
    );

    if user_configured {
        match (
            !wot_urls.is_empty() && !wot_filters.is_empty(),
            !generic_urls.is_empty() && !std_filters.is_empty(),
        ) {
            (true, true) => {
                futures::future::join(
                    found.stream_group(
                        client,
                        &wot_urls,
                        &wot_filters,
                        parsed,
                        true,
                        &parsed.text,
                        contact_pubkeys,
                        limit,
                        on_batch.clone(),
                    ),
                    found.stream_group(
                        client,
                        &generic_urls,
                        &std_filters,
                        parsed,
                        false,
                        &parsed.text,
                        contact_pubkeys,
                        limit,
                        on_batch,
                    ),
                )
                .await;
            }
            (true, false) => {
                found
                    .stream_group(
                        client,
                        &wot_urls,
                        &wot_filters,
                        parsed,
                        true,
                        &parsed.text,
                        contact_pubkeys,
                        limit,
                        on_batch,
                    )
                    .await;
            }
            (false, true) => {
                found
                    .stream_group(
                        client,
                        &generic_urls,
                        &std_filters,
                        parsed,
                        false,
                        &parsed.text,
                        contact_pubkeys,
                        limit,
                        on_batch,
                    )
                    .await;
            }
            (false, false) if allow_pool_fallback && !std_filters.is_empty() => {
                found
                    .stream_group(
                        client,
                        &[],
                        &std_filters,
                        parsed,
                        false,
                        &parsed.text,
                        contact_pubkeys,
                        limit,
                        on_batch,
                    )
                    .await;
            }
            _ => {}
        }
        return;
    }

    // Default relay strategy: WoT relay primary, fallback to generic search
    // relays if WoT is disabled, disconnected, or returns 0 hits.
    let mut wot_hits = 0usize;
    if brainstorm_enabled && !wot_urls.is_empty() && !wot_filters.is_empty() {
        wot_hits = found
            .stream_group(
                client,
                &wot_urls,
                &wot_filters,
                parsed,
                true,
                &parsed.text,
                contact_pubkeys,
                limit,
                on_batch.clone(),
            )
            .await;
    }
    if wot_hits == 0 {
        if !generic_urls.is_empty() && !std_filters.is_empty() {
            found
                .stream_group(
                    client,
                    &generic_urls,
                    &std_filters,
                    parsed,
                    false,
                    &parsed.text,
                    contact_pubkeys,
                    limit,
                    on_batch,
                )
                .await;
        } else if allow_pool_fallback && !std_filters.is_empty() {
            found
                .stream_group(
                    client,
                    &[],
                    &std_filters,
                    parsed,
                    false,
                    &parsed.text,
                    contact_pubkeys,
                    limit,
                    on_batch,
                )
                .await;
        }
    }
}

/// Streaming content search: emits progressive batches through `on_batch`
/// as relays respond (first local-database hits, then streamed relay hits),
/// and returns the complete enriched result list plus the detected
/// `SearchType` when the stream closes.
pub async fn search_content_streaming_with_options(
    query: &str,
    limit: usize,
    tab: &str,
    contact_pubkeys: &[PublicKey],
    options: ContentSearchOptions,
    on_batch: impl FnMut(Vec<ContentSearchResult>) + 'static,
) -> std::result::Result<(Vec<ContentSearchResult>, SearchType), String> {
    let on_batch: OnBatch<'static> = Rc::new(RefCell::new(on_batch));
    if query.is_empty() {
        return Ok((Vec::new(), SearchType::FullText(Box::default())));
    }

    let search_type = query_parser::detect_search_type(query);
    let tab_kinds = tab_default_kinds(tab);

    match &search_type {
        SearchType::FullText(parsed) => {
            let mut parsed = (**parsed).clone();
            if !parsed.author_names.is_empty() {
                let (resolved, unresolved) = resolve_author_names(&parsed.author_names);
                for pk in resolved {
                    if !parsed.authors.contains(&pk) {
                        parsed.authors.push(pk);
                    }
                }
                for name in unresolved {
                    if query_parser::parse_direct_nip05(&name).is_some()
                        && let Ok(Some(res)) =
                            super::profile_search::resolve_nip05_profile(&name).await
                        && !parsed.authors.contains(&res.result.pubkey)
                    {
                        parsed.authors.push(res.result.pubkey);
                    }
                }
            }
            if !parsed.to_mentions.is_empty() {
                let non_hex: Vec<String> = parsed
                    .to_mentions
                    .iter()
                    .filter(|m| PublicKey::from_hex(m).is_err())
                    .cloned()
                    .collect();
                if !non_hex.is_empty() {
                    let (resolved, unresolved) = resolve_author_names(&non_hex);
                    for pk in resolved {
                        if !parsed.to_pubkeys.contains(&pk) {
                            parsed.to_pubkeys.push(pk);
                        }
                    }
                    for mention in unresolved {
                        if query_parser::parse_direct_nip05(&mention).is_some()
                            && let Ok(Some(res)) =
                                super::profile_search::resolve_nip05_profile(&mention).await
                            && !parsed.to_pubkeys.contains(&res.result.pubkey)
                        {
                            parsed.to_pubkeys.push(res.result.pubkey);
                        }
                    }
                }
            }

            let probe_filters =
                query_parser::build_search_filters(&parsed, limit, Some(tab_kinds.clone()));
            if probe_filters.is_empty() {
                return Ok((Vec::new(), search_type));
            }

            let client_opt = NOSTR_CLIENT.peek().clone();
            let client = match client_opt {
                Some(c) => c,
                None => return Err("Nostr client not initialized".to_string()),
            };
            ensure_relays_ready(&client).await;

            let found = Accumulator::new();
            found.add_local(
                local_search::search_local_content(&parsed, &tab_kinds, limit, contact_pubkeys)
                    .await,
                on_batch.clone(),
            );

            let needs_nip50 = probe_filters.iter().any(|f| f.search.is_some());
            let search_urls = get_connected_search_relays(&client).await;
            if search_urls.is_empty() && needs_nip50 {
                return Err(ERR_SEARCH_RELAYS_UNREACHABLE.to_string());
            }

            run_dialect_search_stream(
                &found,
                &client,
                &parsed,
                &tab_kinds,
                limit,
                options,
                &search_urls,
                !needs_nip50,
                contact_pubkeys,
                on_batch.clone(),
            )
            .await;

            let mut final_results = apply_client_side_filters(found.finish(), &parsed);
            enrich_with_engagement(&mut final_results).await;
            log::debug!(
                "Content search for '{}' returned {} results",
                query,
                final_results.len()
            );
            Ok((final_results, search_type))
        }
        SearchType::Hashtag(tag) => {
            let client_opt = NOSTR_CLIENT.peek().clone();
            let client = match client_opt {
                Some(c) => c,
                None => return Err("Nostr client not initialized".to_string()),
            };
            ensure_relays_ready(&client).await;

            let found = Accumulator::new();
            let local_parsed = ParsedSearchQuery {
                raw: format!("#{tag}"),
                hashtags: vec![tag.clone()],
                ..Default::default()
            };
            found.add_local(
                local_search::search_local_content(
                    &local_parsed,
                    &tab_kinds,
                    limit,
                    contact_pubkeys,
                )
                .await,
                on_batch.clone(),
            );

            let search_urls = get_connected_search_relays(&client).await;
            run_dialect_search_stream(
                &found,
                &client,
                &local_parsed,
                &tab_kinds,
                limit,
                options,
                &search_urls,
                true,
                contact_pubkeys,
                on_batch,
            )
            .await;

            let mut final_results = found.finish();
            final_results.sort_compact_by_key(|b| std::cmp::Reverse(b.relevance));
            enrich_with_engagement(&mut final_results).await;
            Ok((final_results, search_type))
        }
        SearchType::AddressLookup { coordinate, relays } => {
            if let Ok(Some(event)) = resolve_naddr_verified(coordinate, relays).await {
                let is_from_contact = contact_pubkeys.contains(&event.pubkey);
                let hit = ContentSearchResult {
                    event,
                    is_from_contact,
                    relevance: 10_000,
                    server_rank: None,
                    source_is_wot: false,
                    engagement: None,
                };
                let batch = vec![hit.clone()];
                (on_batch.borrow_mut())(batch.clone());
                return Ok((batch, search_type));
            }
            Ok((Vec::new(), search_type))
        }
        _ => Ok((Vec::new(), search_type)),
    }
}

async fn enrich_with_engagement(results: &mut [ContentSearchResult]) {
    let event_ids: Vec<EventId> = results.iter().map(|r| r.event.id).collect();
    let engagement_map = engagement_fetch::fetch_engagement(&event_ids)
        .await
        .unwrap_or_default();
    for result in results.iter_mut() {
        if let Some(data) = engagement_map.get(&result.event.id) {
            result.engagement = Some(data.clone());
        }
    }
}

fn apply_client_side_filters(
    results: Vec<ContentSearchResult>,
    query: &ParsedSearchQuery,
) -> Vec<ContentSearchResult> {
    results
        .into_iter()
        .filter(|result| local_search::event_matches_query_predicates(&result.event, query))
        .collect()
}

/// Rank-preserving single-kind NIP-50 search used by the mention dialog and AI tools.
async fn search_kind_ranked(
    query: &str,
    kind: Kind,
    limit: usize,
    contact_pubkeys: &[PublicKey],
    with_engagement: bool,
) -> std::result::Result<Vec<ContentSearchResult>, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let client_opt = NOSTR_CLIENT.peek().clone();
    let client = match client_opt {
        Some(c) => c,
        None => return Err("Nostr client not initialized".to_string()),
    };
    ensure_relays_ready(&client).await;

    let parsed = ParsedSearchQuery {
        raw: trimmed.to_string(),
        text: trimmed.to_string(),
        ..Default::default()
    };
    let search_urls = get_connected_search_relays(&client).await;
    let found = Accumulator::new();
    let noop: OnBatch<'static> = Rc::new(RefCell::new(|_| {}));

    run_dialect_search_stream(
        &found,
        &client,
        &parsed,
        &[kind],
        limit,
        ContentSearchOptions::default(),
        &search_urls,
        search_urls.is_empty(),
        contact_pubkeys,
        noop,
    )
    .await;

    let mut results = found.finish();
    results.sort_compact_by(|a, b| match (a.server_rank, b.server_rank) {
        (Some(ra), Some(rb)) => ra.cmp(&rb),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => b.relevance.cmp(&a.relevance),
    });
    results.truncate(limit);

    if with_engagement {
        enrich_with_engagement(&mut results).await;
    }
    Ok(results)
}

/// Search raw text notes (no operator parsing). Used by the mention dialog
/// and AI tools, which need raw-string full-text behavior.
pub async fn search_text_notes(
    query: &str,
    limit: usize,
    contact_pubkeys: &[PublicKey],
) -> std::result::Result<Vec<ContentSearchResult>, String> {
    log::debug!("Searching for text notes matching: {}", query);
    search_kind_ranked(query, Kind::TextNote, limit, contact_pubkeys, true).await
}

/// Search raw articles (no operator parsing). Used by the mention dialog.
pub async fn search_articles(
    query: &str,
    limit: usize,
    contact_pubkeys: &[PublicKey],
) -> std::result::Result<Vec<ContentSearchResult>, String> {
    log::debug!("Searching for articles matching: {}", query);
    search_kind_ranked(query, Kind::LongFormTextNote, limit, contact_pubkeys, false).await
}

/// Reuse the DB-first contact pubkey loader from `profile_search` so `/search`
/// mount never makes redundant kind-3 network fetches.
pub async fn get_contact_pubkeys() -> Vec<PublicKey> {
    super::profile_search::get_contact_pubkeys().await
}

fn calculate_relevance(
    event: &Event,
    query: &str,
    is_from_contact: bool,
    spam_window: &mut DuplicateSpamWindow,
) -> u32 {
    let query_lower = query.to_lowercase();
    let content_lower = event.content.to_lowercase();
    let pubkey_hex = event.pubkey.to_hex();
    let wot = crate::stores::social::wot_store::wot_score(&pubkey_hex);
    let mut relevance = 0u32;
    if is_from_contact {
        relevance += 10000;
    } else if wot > 0 {
        relevance += u32::from(wot) * 25;
    }
    if !query_lower.is_empty() {
        if content_lower.contains(&query_lower) {
            relevance += 500;
        }
        if content_lower.starts_with(&query_lower) {
            relevance += 300;
        }
    }
    let now_secs = crate::platform::timestamp::now_secs();
    let age_seconds = now_secs.saturating_sub(event.created_at.as_secs());
    let age_days = age_seconds / 86400;
    if age_days < 1 {
        relevance += 200;
    } else if age_days < 7 {
        relevance += 100;
    } else if age_days < 30 {
        relevance += 50;
    }
    let is_trusted = is_from_contact || wot >= 25;
    if nostrblue_protocol::anti_spam::classify_spam(event, is_trusted, spam_window).is_spam() {
        relevance = relevance.saturating_sub(2000);
    }
    relevance
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    #[test]
    fn wot_content_bonus_is_strictly_monotonically_decreasing() {
        assert!(wot_content_bonus(0) > wot_content_bonus(1));
        assert!(wot_content_bonus(1) > wot_content_bonus(5));
        assert!(wot_content_bonus(5) > wot_content_bonus(20));
    }

    #[test]
    fn hoisted_spam_window_penalizes_cross_event_duplicates() {
        let mut window = DuplicateSpamWindow::new(16);
        let text = "Buy cheap followers now at spam.example.com for instant growth!";
        let mut scores = Vec::new();
        for _ in 0..4 {
            let keys = Keys::generate();
            let ev = EventBuilder::new(Kind::TextNote, text)
                .finalize(&keys)
                .unwrap();
            scores.push(calculate_relevance(&ev, "followers", false, &mut window));
        }
        assert!(
            scores[0] > *scores.last().unwrap(),
            "hoisted DuplicateSpamWindow must penalize repeated cross-event spam: {scores:?}"
        );
    }

    #[test]
    fn structural_filter_validation_drops_wrong_kind_context_events() {
        let keys = Keys::generate();
        let note = EventBuilder::new(Kind::TextNote, "hello world")
            .finalize(&keys)
            .unwrap();
        let metadata = EventBuilder::new(Kind::Metadata, r#"{"name":"alice"}"#)
            .finalize(&keys)
            .unwrap();
        let filter = Filter::new()
            .kind(Kind::TextNote)
            .search("hello observer:be7bf5de068c1d842ed34a7c270507ec940f5ea51671cfd062a95e9d09420d0a sort:rank")
            .limit(10);
        assert!(matches_filter_structurally(&filter, &note));
        assert!(!matches_filter_structurally(&filter, &metadata));
    }

    #[test]
    fn verify_coordinate_event_enforces_kind_pubkey_and_d_tag() {
        let author = Keys::generate();
        let other = Keys::generate();
        let coord = Coordinate::new(Kind::LongFormTextNote, author.public_key()).identifier("slug-1");

        let exact = EventBuilder::new(Kind::LongFormTextNote, "body")
            .tags(vec![Tag::parse(["d", "slug-1"]).unwrap()])
            .finalize(&author)
            .unwrap();
        let wrong_d = EventBuilder::new(Kind::LongFormTextNote, "body")
            .tags(vec![Tag::parse(["d", "slug-2"]).unwrap()])
            .finalize(&author)
            .unwrap();
        let wrong_author = EventBuilder::new(Kind::LongFormTextNote, "body")
            .tags(vec![Tag::parse(["d", "slug-1"]).unwrap()])
            .finalize(&other)
            .unwrap();
        let wrong_kind = EventBuilder::new(Kind::TextNote, "body")
            .tags(vec![Tag::parse(["d", "slug-1"]).unwrap()])
            .finalize(&author)
            .unwrap();

        assert!(verify_coordinate_event(&exact, &coord));
        assert!(!verify_coordinate_event(&wrong_d, &coord));
        assert!(!verify_coordinate_event(&wrong_author, &coord));
        assert!(!verify_coordinate_event(&wrong_kind, &coord));
    }

    #[test]
    fn client_side_filter_uses_word_boundary_exclude() {
        let keys = Keys::generate();
        let artist_ev = EventBuilder::new(Kind::TextNote, "talented artist")
            .finalize(&keys)
            .unwrap();
        let art_ev = EventBuilder::new(Kind::TextNote, "fine art show")
            .finalize(&keys)
            .unwrap();
        let make = |event: Event| ContentSearchResult {
            event,
            is_from_contact: false,
            relevance: 1,
            server_rank: None,
            source_is_wot: false,
            engagement: None,
        };
        let q = query_parser::parse_query("-art");
        let filtered = apply_client_side_filters(vec![make(artist_ev.clone()), make(art_ev)], &q);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].event.id, artist_ev.id);
    }
}
