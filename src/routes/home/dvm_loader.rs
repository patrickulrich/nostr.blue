//! NIP-90 `kind:5300` Content Discovery DVM feed loader for Home (`FeedSource::Dvm`).
//!
//! Sends a `kind:5300` content-discovery job request (listen-first via
//! `subscription_manager::ReqWatcher` when signed in, falling back to the
//! provider's latest public `kind:6300` result when signed out or on timeout),
//! extracts ordered `["e", id]`, `["a", coord]`, and `["p", pk]` entries from
//! the `kind:6300` JSON payload, and hydrates referenced events via
//! [`nostr_client::fetch`].

use crate::feeds::definition::HomeContentTypes;
use crate::stores::subscription_manager::{ReqWatcher, SubTarget};
use crate::stores::{nostr_client, publish_queue, relay};
use dioxus::prelude::ReadableExt;
use nostr::event::{Event, EventBuilder, EventId, Kind, Tag};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostr::nips::nip01::Coordinate;
use nostr::nips::nip19::{FromBech32, Nip19};
use nostr::types::url::RelayUrl;
use nostrblue_protocol::CompactSortExt;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// NIP-90 Content Discovery job request kind.
pub const KIND_CONTENT_DISCOVERY: u16 = 5300;
/// NIP-90 Content Discovery job result kind (`5300 + 1000`).
pub const KIND_CONTENT_DISCOVERY_RESULT: u16 = 6300;
/// NIP-89 handler announcement kind referenced by optional DVM `d_tag`s.
const KIND_APP_HANDLER: u16 = 31990;

const MAX_DVM_ITEMS: usize = 200;
const MAX_DVM_COORDINATE_FILTERS: usize = 40;
const MAX_DVM_AUTHOR_HYDRATE: usize = 50;
const MAX_EVENTS_PER_RECOMMENDED_AUTHOR: usize = 3;
const DVM_JOB_TIMEOUT_SECS: u64 = 12;

const DEFAULT_DVM_RELAYS: &[&str] = &[
    "wss://relay.damus.io",
    "wss://nos.lol",
    "wss://nostr.wine",
    "wss://relay.primal.net",
];

/// Ordered recommendation reference extracted from a NIP-90 `kind:6300` result.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DvmResultItem {
    /// Specific event ID (`["e", "<hex>"]`).
    Event(EventId),
    /// Addressable event coordinate (`["a", "<kind>:<pubkey>:<d>"]`).
    Address(Coordinate),
    /// Recommended author pubkey (`["p", "<hex>"]`).
    Author(PublicKey),
}

/// Parsed user input for adding a DVM source (`hex`, `npub1…`, `nprofile1…`,
/// `naddr1…`, or `<hex>:<d_tag>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedDvmSourceInput {
    pub pubkey_hex: String,
    pub d_tag: Option<String>,
    pub relays: Vec<String>,
}

/// Parse a DVM identifier (`hex`, `npub1…`, `nprofile1…`, `naddr1…`, or
/// `<hex>:<d_tag>`) into canonical pubkey hex, optional `d_tag`, and relay hints.
pub fn parse_dvm_source_input(raw: &str) -> Option<ParsedDvmSourceInput> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed
        .strip_prefix("nostr:")
        .or_else(|| trimmed.strip_prefix("NOSTR:"))
        .unwrap_or(trimmed)
        .trim();

    if let Ok(pk) = PublicKey::from_hex(stripped) {
        return Some(ParsedDvmSourceInput {
            pubkey_hex: pk.to_hex(),
            d_tag: None,
            relays: Vec::new(),
        });
    }

    if let Ok(nip19) = Nip19::from_bech32(stripped) {
        return match nip19 {
            Nip19::Pubkey(pk) => Some(ParsedDvmSourceInput {
                pubkey_hex: pk.to_hex(),
                d_tag: None,
                relays: Vec::new(),
            }),
            Nip19::Profile(profile) => Some(ParsedDvmSourceInput {
                pubkey_hex: profile.public_key.to_hex(),
                d_tag: None,
                relays: profile.relays.into_iter().map(|r| r.to_string()).collect(),
            }),
            Nip19::Coordinate(coord) => {
                let d_tag = (!coord.coordinate.identifier.trim().is_empty())
                    .then(|| coord.coordinate.identifier.trim().to_string());
                Some(ParsedDvmSourceInput {
                    pubkey_hex: coord.coordinate.public_key.to_hex(),
                    d_tag,
                    relays: coord.relays.into_iter().map(|r| r.to_string()).collect(),
                })
            }
            _ => None,
        };
    }

    if let Some((pk_hex, d_part)) = stripped.split_once(':')
        && let Ok(pk) = PublicKey::from_hex(pk_hex.trim())
    {
        let d_tag = (!d_part.trim().is_empty()).then(|| d_part.trim().to_string());
        return Some(ParsedDvmSourceInput {
            pubkey_hex: pk.to_hex(),
            d_tag,
            relays: Vec::new(),
        });
    }

    None
}

/// Extract the original `kind:5300` request event ID from an embedded
/// `["request", "<json>"]` tag on a `kind:6300` event, if present.
fn extract_embedded_request_id(response: &Event) -> Option<EventId> {
    for tag in response.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) == Some("request")
            && let Some(raw_json) = slice.get(1)
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_json)
            && let Some(id_hex) = val.get("id").and_then(|v| v.as_str())
            && let Ok(eid) = EventId::from_hex(id_hex)
        {
            return Some(eid);
        }
    }
    None
}

/// Extract ordered `["e", id]`, `["a", coord]`, and `["p", pk]` items from a
/// NIP-90 `kind:6300` content-discovery result event.
///
/// Prefers the JSON tag array in `event.content` (`[["e", ...], ["p", ...], ...]`)
/// and falls back to `event.tags` (`e` and `a` tags only, excluding the `kind:5300`
/// job request reference and outer NIP-90 customer `p` tags) when `content` is
/// not a JSON tag array.
pub fn extract_kind_6300_items(
    response: &Event,
    request_id: Option<EventId>,
) -> Vec<DvmResultItem> {
    if response.kind != Kind::from(KIND_CONTENT_DISCOVERY_RESULT) {
        return Vec::new();
    }

    let mut seen: HashSet<DvmResultItem> = HashSet::new();
    let mut ordered: Vec<DvmResultItem> = Vec::new();

    if let Ok(content_tags) = serde_json::from_str::<Vec<Vec<String>>>(&response.content) {
        for row in content_tags {
            if row.len() < 2 {
                continue;
            }
            let item = match row[0].as_str() {
                "e" => EventId::from_hex(row[1].trim()).ok().map(DvmResultItem::Event),
                "a" => Coordinate::parse(row[1].trim())
                    .ok()
                    .map(DvmResultItem::Address),
                "p" => PublicKey::from_hex(row[1].trim())
                    .ok()
                    .map(DvmResultItem::Author),
                _ => None,
            };
            if let Some(entry) = item
                && seen.insert(entry.clone())
            {
                ordered.push(entry);
                if ordered.len() >= MAX_DVM_ITEMS {
                    break;
                }
            }
        }
        return ordered;
    }

    // Fallback when `content` is not a JSON tag array: inspect `event.tags`
    // while strictly skipping the NIP-90 job-request `e` tag and outer `p` tags.
    let embedded_request_id = extract_embedded_request_id(response);
    let mut skipped_implicit_request_e = false;

    for tag in response.tags.iter() {
        let slice = tag.as_slice();
        if slice.len() < 2 {
            continue;
        }
        let item = match slice[0].as_str() {
            "e" => {
                let Ok(eid) = EventId::from_hex(slice[1].trim()) else {
                    continue;
                };
                if request_id == Some(eid) || embedded_request_id == Some(eid) {
                    continue;
                }
                if slice
                    .get(3)
                    .map(|m| m.trim().to_ascii_lowercase())
                    .is_some_and(|m| matches!(m.as_str(), "request" | "job"))
                {
                    continue;
                }
                if request_id.is_none()
                    && embedded_request_id.is_none()
                    && !skipped_implicit_request_e
                {
                    skipped_implicit_request_e = true;
                    continue;
                }
                Some(DvmResultItem::Event(eid))
            }
            "a" => Coordinate::parse(slice[1].trim())
                .ok()
                .map(DvmResultItem::Address),
            _ => None,
        };
        if let Some(entry) = item
            && seen.insert(entry.clone())
        {
            ordered.push(entry);
            if ordered.len() >= MAX_DVM_ITEMS {
                break;
            }
        }
    }

    ordered
}

/// Reassemble hydrated events preserving DVM rank order across `e`, `a`, and `p` items.
pub fn reassemble_dvm_events(items: &[DvmResultItem], fetched: Vec<Event>) -> Vec<Event> {
    let mut by_id: HashMap<EventId, Event> = HashMap::new();
    let mut by_coord: HashMap<(Kind, PublicKey, String), Event> = HashMap::new();
    let mut by_author: HashMap<PublicKey, Vec<Event>> = HashMap::new();

    for ev in fetched {
        by_id.entry(ev.id).or_insert_with(|| ev.clone());
        if ev.kind.is_addressable()
            && let Some(d_tag) = ev.tags.identifier()
        {
            let key = (ev.kind, ev.pubkey, d_tag);
            let replace = by_coord
                .get(&key)
                .is_none_or(|prev| (ev.created_at, Reverse(ev.id)) > (prev.created_at, Reverse(prev.id)));
            if replace {
                by_coord.insert(key, ev.clone());
            }
        }
        by_author.entry(ev.pubkey).or_default().push(ev);
    }

    for author_events in by_author.values_mut() {
        author_events.sort_compact_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
    }

    let mut out: Vec<Event> = Vec::with_capacity(items.len());
    let mut emitted: HashSet<EventId> = HashSet::new();

    for item in items {
        match item {
            DvmResultItem::Event(id) => {
                if let Some(ev) = by_id.get(id)
                    && emitted.insert(ev.id)
                {
                    out.push(ev.clone());
                }
            }
            DvmResultItem::Address(coord) => {
                let key = (coord.kind, coord.public_key, coord.identifier.clone());
                if let Some(ev) = by_coord.get(&key)
                    && emitted.insert(ev.id)
                {
                    out.push(ev.clone());
                }
            }
            DvmResultItem::Author(pk) => {
                if let Some(events) = by_author.get(pk) {
                    let mut taken = 0usize;
                    for ev in events {
                        if emitted.insert(ev.id) {
                            out.push(ev.clone());
                            taken += 1;
                            if taken >= MAX_EVENTS_PER_RECOMMENDED_AUTHOR {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    out
}

/// Build an unsigned NIP-90 `kind:5300` content-discovery request event targeting
/// `provider_pubkey`, with optional NIP-89 handler `d_tag` and response `relays`.
pub fn build_kind_5300_request(
    provider_pubkey: PublicKey,
    d_tag: Option<&str>,
    relay_urls: &[RelayUrl],
) -> EventBuilder {
    let mut tags: Vec<Tag> = vec![Tag::public_key(provider_pubkey)];
    if let Some(d) = d_tag.map(str::trim).filter(|s| !s.is_empty()) {
        let coord = format!("{KIND_APP_HANDLER}:{}:{d}", provider_pubkey.to_hex());
        tags.push(Tag::custom("a", vec![coord]));
        if let Ok(param_tag) = Tag::parse(["param", "d", d]) {
            tags.push(param_tag);
        }
    }
    if !relay_urls.is_empty() {
        let mut relays_vals = vec!["relays".to_string()];
        for u in relay_urls.iter().take(5) {
            relays_vals.push(u.as_str().to_string());
        }
        if let Ok(relays_tag) = Tag::parse(relays_vals) {
            tags.push(relays_tag);
        }
    }
    EventBuilder::new(Kind::from(KIND_CONTENT_DISCOVERY), "").tags(tags)
}

async fn resolve_target_relays(
    client: &nostr_sdk::client::Client,
    provider_pubkey: PublicKey,
    custom_relays: &[String],
) -> Vec<RelayUrl> {
    let mut candidates: Vec<String> = Vec::new();
    for raw in custom_relays {
        let trimmed = raw.trim();
        if !trimmed.is_empty()
            && !candidates
                .iter()
                .any(|u| u.trim_end_matches('/') == trimmed.trim_end_matches('/'))
        {
            candidates.push(trimmed.to_string());
        }
    }
    for &default_url in DEFAULT_DVM_RELAYS {
        if !candidates
            .iter()
            .any(|u| u.trim_end_matches('/') == default_url.trim_end_matches('/'))
        {
            candidates.push(default_url.to_string());
        }
    }

    let indexer_filter = Filter::new()
        .author(provider_pubkey)
        .kind(Kind::RelayList)
        .limit(1);
    if let Ok(events) =
        relay::nip65::fetch_events_from_indexers(client, indexer_filter, Duration::from_secs(3))
            .await
        && let Some(ev) = events.into_iter().max_by_key(|e| e.created_at)
    {
        for r in relay::nip65::parse_relay_list_event(&ev) {
            if !candidates
                .iter()
                .any(|u| u.trim_end_matches('/') == r.url.trim_end_matches('/'))
            {
                candidates.push(r.url);
            }
        }
    }

    let mut urls = relay::coverage::ensure_gossip_relays_connected(client, &candidates).await;
    let read_relays = client
        .relays()
        .with_capabilities(nostr_sdk::relay::RelayCapabilities::READ)
        .await;
    for (url, r) in read_relays {
        if r.status().is_connected() && !urls.contains(&url) {
            urls.push(url);
        }
    }
    urls
}

async fn fetch_recent_public_kind_6300(
    provider_pubkey: PublicKey,
    relay_urls: &[RelayUrl],
) -> Result<Event, String> {
    let filter = Filter::new()
        .kind(Kind::from(KIND_CONTENT_DISCOVERY_RESULT))
        .author(provider_pubkey)
        .limit(5);
    let target = if relay_urls.is_empty() {
        nostr_client::FetchTarget::Auto(vec![filter])
    } else {
        nostr_client::FetchTarget::Targeted(
            relay_urls
                .iter()
                .cloned()
                .map(|u| (u, vec![filter.clone()]))
                .collect(),
        )
    };
    let responses = nostr_client::fetch(target, nostr_client::FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch DVM results: {e}"))?;
    responses
        .into_iter()
        .filter(|ev| ev.kind == Kind::from(KIND_CONTENT_DISCOVERY_RESULT))
        .max_by_key(|ev| (ev.created_at, Reverse(ev.id)))
        .ok_or_else(|| "No recent kind:6300 feed results found for this DVM".to_string())
}

/// Execute a NIP-90 `kind:5300` -> `kind:6300` content-discovery flow for one
/// [`FeedSource::Dvm`] source and hydrate all referenced events via [`nostr_client::fetch`].
pub async fn fetch_dvm_source_events(
    pubkey_str: &str,
    d_tag: Option<&str>,
    custom_relays: &[String],
    content_types: HomeContentTypes,
) -> Result<Vec<Event>, String> {
    let provider_pubkey = PublicKey::parse(pubkey_str.trim())
        .map_err(|e| format!("Invalid DVM pubkey: {e}"))?;
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    nostr_client::ensure_relays_ready(&client).await;

    let relay_urls = resolve_target_relays(&client, provider_pubkey, custom_relays).await;

    let (response_event, request_id) = if *nostr_client::HAS_SIGNER.peek() {
        let builder = build_kind_5300_request(provider_pubkey, d_tag, &relay_urls);
        match publish_queue::signing::sign_event_builder(builder).await {
            Ok(signed_request) => {
                let req_id = signed_request.id;
                let req_id_hex = req_id.to_hex();
                let result_filter = Filter::new()
                    .kind(Kind::from(KIND_CONTENT_DISCOVERY_RESULT))
                    .author(provider_pubkey)
                    .event(req_id)
                    .limit(5);
                let sub_target = if relay_urls.is_empty() {
                    SubTarget::Auto(result_filter)
                } else {
                    SubTarget::Targeted(
                        relay_urls
                            .iter()
                            .cloned()
                            .map(|u| (u, vec![result_filter.clone()]))
                            .collect(),
                    )
                };

                let mut live_result: Option<Event> = None;
                if let Ok(mut watcher) =
                    ReqWatcher::open(client.clone(), sub_target, None, "home_dvm_5300").await
                {
                    let mut target_relays = relay::get_write_relays();
                    for u in &relay_urls {
                        let s = u.as_str();
                        if !target_relays
                            .iter()
                            .any(|r| r.trim_end_matches('/') == s.trim_end_matches('/'))
                        {
                            target_relays.push(s.to_string());
                        }
                    }
                    let mut metadata = HashMap::new();
                    metadata.insert(
                        publish_queue::processor::ALLOW_WRITE_FALLBACK.to_string(),
                        "1".to_string(),
                    );
                    publish_queue::enqueue(
                        signed_request,
                        publish_queue::types::QueueEventType::Other("dvm".to_string()),
                        Some(target_relays),
                        metadata,
                    )
                    .await;

                    let (found, _end) = watcher
                        .wait(Duration::from_secs(DVM_JOB_TIMEOUT_SECS), |ev| {
                            let matched = ev.pubkey == provider_pubkey
                                && ev.kind == Kind::from(KIND_CONTENT_DISCOVERY_RESULT)
                                && ev.tags.iter().any(|t| {
                                    let s = t.as_slice();
                                    s.len() >= 2
                                        && s[0] == "e"
                                        && s[1].eq_ignore_ascii_case(&req_id_hex)
                                });
                            async move { matched.then_some(ev) }
                        })
                        .await;
                    watcher.close().await;
                    live_result = found;
                }

                match live_result {
                    Some(ev) => (ev, Some(req_id)),
                    None => {
                        log::info!(
                            "Home DVM kind:5300 timed out for {}; falling back to recent public kind:6300",
                            provider_pubkey.to_hex()
                        );
                        (
                            fetch_recent_public_kind_6300(provider_pubkey, &relay_urls).await?,
                            None,
                        )
                    }
                }
            }
            Err(e) => {
                log::warn!("Failed to sign Home DVM kind:5300 request ({e}); trying recent public kind:6300");
                (
                    fetch_recent_public_kind_6300(provider_pubkey, &relay_urls).await?,
                    None,
                )
            }
        }
    } else {
        (
            fetch_recent_public_kind_6300(provider_pubkey, &relay_urls).await?,
            None,
        )
    };

    let items = extract_kind_6300_items(&response_event, request_id);
    if items.is_empty() {
        return Ok(Vec::new());
    }

    let mut event_ids: Vec<EventId> = Vec::new();
    let mut coordinates: Vec<Coordinate> = Vec::new();
    let mut authors: Vec<PublicKey> = Vec::new();
    for item in &items {
        match item {
            DvmResultItem::Event(id) => event_ids.push(*id),
            DvmResultItem::Address(coord) => coordinates.push(coord.clone()),
            DvmResultItem::Author(pk) => authors.push(*pk),
        }
    }

    let mut filters: Vec<Filter> = Vec::new();
    if !event_ids.is_empty() {
        let id_count = event_ids.len();
        filters.push(Filter::new().ids(event_ids).limit(id_count));
    }
    for coord in coordinates.iter().take(MAX_DVM_COORDINATE_FILTERS) {
        filters.push(
            Filter::new()
                .kind(coord.kind)
                .author(coord.public_key)
                .identifier(&coord.identifier)
                .limit(1),
        );
    }
    if !authors.is_empty() {
        let bounded_authors: Vec<PublicKey> =
            authors.into_iter().take(MAX_DVM_AUTHOR_HYDRATE).collect();
        filters.push(
            Filter::new()
                .authors(bounded_authors)
                .kinds(content_types.all_kinds())
                .limit(50),
        );
    }
    if filters.is_empty() {
        return Ok(Vec::new());
    }

    let hydrated = nostr_client::fetch(filters, nostr_client::FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to hydrate DVM feed events: {e}"))?;

    Ok(reassemble_dvm_events(&items, hydrated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr::key::Keys;
    use nostr::nips::nip19::{Nip19Coordinate, Nip19Profile, ToBech32};
    use nostr::types::Timestamp;

    fn sign(keys: &Keys, kind: u16, content: &str, tags: Vec<Tag>, ts: u64) -> Event {
        EventBuilder::new(Kind::from(kind), content)
            .tags(tags)
            .custom_created_at(Timestamp::from(ts))
            .finalize(keys)
            .unwrap()
    }

    #[test]
    fn extracts_e_a_and_p_entries_from_kind_6300_json_preserving_rank_and_dedup() {
        let author = Keys::generate();
        let rec_author = Keys::generate();
        let dvm = Keys::generate();

        let n1 = sign(&author, 1, "First", vec![], 100);
        let n2 = sign(&author, 1, "Second", vec![], 200);
        let article = sign(
            &author,
            30023,
            "Essay",
            vec![Tag::identifier("essay-1")],
            150,
        );
        let rec_post = sign(&rec_author, 1, "From recommended author", vec![], 300);

        let coord_str = format!("30023:{}:essay-1", author.public_key().to_hex());
        let payload = serde_json::json!([
            ["e", n1.id.to_hex()],
            ["a", coord_str],
            ["p", rec_author.public_key().to_hex()],
            ["e", n2.id.to_hex()],
            ["e", n1.id.to_hex()],
            ["e", "not-valid-hex"],
            ["x", "ignored"],
        ])
        .to_string();

        let resp = sign(&dvm, KIND_CONTENT_DISCOVERY_RESULT, &payload, vec![], 500);
        let items = extract_kind_6300_items(&resp, None);
        assert_eq!(
            items,
            vec![
                DvmResultItem::Event(n1.id),
                DvmResultItem::Address(
                    Coordinate::new(Kind::LongFormTextNote, author.public_key())
                        .identifier("essay-1")
                ),
                DvmResultItem::Author(rec_author.public_key()),
                DvmResultItem::Event(n2.id),
            ]
        );

        let ordered = reassemble_dvm_events(
            &items,
            vec![n2.clone(), rec_post.clone(), article.clone(), n1.clone()],
        );
        let ids: Vec<EventId> = ordered.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![n1.id, article.id, rec_post.id, n2.id]);
    }

    #[test]
    fn kind_6300_fallback_ignores_request_e_tag_outer_p_tag_and_non_6300_events() {
        let user = Keys::generate();
        let dvm = Keys::generate();
        let req = sign(&user, KIND_CONTENT_DISCOVERY, "", vec![], 10);
        let rec = sign(&user, 1, "Recommended", vec![], 20);

        let resp = sign(
            &dvm,
            KIND_CONTENT_DISCOVERY_RESULT,
            "",
            vec![
                Tag::event(req.id),
                Tag::event(rec.id),
                Tag::public_key(user.public_key()),
            ],
            30,
        );
        let items = extract_kind_6300_items(&resp, Some(req.id));
        assert_eq!(items, vec![DvmResultItem::Event(rec.id)]);

        let wrong_kind = sign(&dvm, 1, &serde_json::json!([["e", rec.id.to_hex()]]).to_string(), vec![], 35);
        assert!(extract_kind_6300_items(&wrong_kind, None).is_empty());
    }

    #[test]
    fn parses_dvm_source_inputs_across_hex_npub_nprofile_and_naddr() {
        let keys = Keys::generate();
        let pk = keys.public_key();
        let hex = pk.to_hex();

        let from_hex = parse_dvm_source_input(&hex).expect("hex");
        assert_eq!(from_hex.pubkey_hex, hex);
        assert_eq!(from_hex.d_tag, None);

        let npub = pk.to_bech32().unwrap();
        let from_npub = parse_dvm_source_input(&format!("nostr:{npub}")).expect("npub");
        assert_eq!(from_npub.pubkey_hex, hex);

        let relay_url = RelayUrl::parse("wss://relay.example.com").unwrap();
        let nprofile = Nip19Profile::new(pk, [relay_url.clone()])
            .to_bech32()
            .unwrap();
        let from_nprofile = parse_dvm_source_input(&nprofile).expect("nprofile");
        assert_eq!(from_nprofile.pubkey_hex, hex);
        assert_eq!(from_nprofile.relays, vec!["wss://relay.example.com".to_string()]);

        let naddr = Nip19Coordinate::new(
            Coordinate::new(Kind::from(KIND_APP_HANDLER), pk).identifier("trending-v1"),
            [relay_url],
        )
        .to_bech32()
        .unwrap();
        let from_naddr = parse_dvm_source_input(&naddr).expect("naddr");
        assert_eq!(from_naddr.pubkey_hex, hex);
        assert_eq!(from_naddr.d_tag.as_deref(), Some("trending-v1"));
        assert_eq!(from_naddr.relays, vec!["wss://relay.example.com".to_string()]);

        assert!(parse_dvm_source_input("not-a-valid-dvm").is_none());
    }

    #[test]
    fn builds_kind_5300_request_with_provider_d_tag_and_relays() {
        let user = Keys::generate();
        let dvm = Keys::generate();
        let relays = vec![RelayUrl::parse("wss://relay.damus.io").unwrap()];
        let ev = build_kind_5300_request(dvm.public_key(), Some("hot-feed"), &relays)
            .finalize(&user)
            .unwrap();
        let dvm_hex = dvm.public_key().to_hex();
        let expected_coord = format!("31990:{dvm_hex}:hot-feed");
        assert_eq!(ev.kind, Kind::from(KIND_CONTENT_DISCOVERY));
        assert!(ev.tags.iter().any(|t| t.as_slice() == ["p", dvm_hex.as_str()]));
        assert!(ev.tags.iter().any(|t| t.as_slice() == ["a", expected_coord.as_str()]));
        assert!(ev.tags.iter().any(|t| t.as_slice() == ["param", "d", "hot-feed"]));
        assert!(ev.tags.iter().any(|t| t.as_slice() == ["relays", "wss://relay.damus.io"]));
    }
}
