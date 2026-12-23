//! Custom NIPs (kind 30817)
//!
//! Functions for community NIP proposals - addressable events for custom NIPs.
use super::facade::{fetch, fetch_event_by_id, FetchProfile, FetchTarget};
use super::fetching::{fetch_custom_nip_events, fetch_events_aggregated, get_client};
use super::signals::HAS_SIGNER;
use super::types::PublishResult;
use dioxus::prelude::ReadableExt;
use nostr_sdk::prelude::*;
use std::collections::HashMap;
use std::time::Duration;
/// Kind 30817 - Custom NIP (addressable event)
///
/// A community-driven event type for proposing and discussing custom NIPs.
/// Uses the addressable event pattern (30000-39999 range) for deduplication.
///
/// # Event Schema
/// - **Kind**: 30817 (addressable, parameterized replaceable)
/// - **Content**: Markdown body of the NIP proposal
///
/// # Required Tags
/// - `d`: Unique identifier for this NIP (e.g., "my-custom-nip" or UUID)
/// - `title`: Human-readable title of the proposal
///
/// # Optional Tags
/// - `k`: Related event kinds this NIP affects (can appear multiple times)
/// - `alt`: NIP-31 fallback description for clients that don't support this kind
///
/// # Example
/// ```json
/// {
///   "kind": 30817,
///   "content": "# My Custom NIP\n\nThis NIP defines...",
///   "tags": [
///     ["d", "my-custom-nip"],
///     ["title", "My Custom NIP"],
///     ["k", "1"],
///     ["k", "6"],
///     ["alt", "Custom NIP proposal: My Custom NIP"]
///   ]
/// }
/// ```
///
/// # References
/// - NIP-33: Parameterized Replaceable Events
/// - NIP-31: Alt tag for unknown event kinds
pub const KIND_CUSTOM_NIP: u16 = 30817;
/// Fetch custom NIPs (kind 30817) from connected READ relays + GOSSIP knowledge-base relays,
/// deduplicated by `(pubkey, d-tag)` keeping the newest revision.
pub async fn fetch_custom_nips(
    limit: usize,
    until: Option<u64>,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let filter = {
        let mut f = Filter::new()
            .kind(Kind::Custom(KIND_CUSTOM_NIP))
            .limit(limit);
        if let Some(until_ts) = until {
            f = f.until(Timestamp::from(until_ts));
        }
        f
    };

    let mut events = fetch_custom_nip_events(filter.clone(), Duration::from_secs(10))
        .await
        .unwrap_or_default();

    // Also query GOSSIP-only knowledge-base relays (hosts for NKBIP / NIPs-on-Nostr specs).
    if let Some(client) = get_client() {
        let kb_relays = crate::stores::relay::specialty::ensure_knowledge_relays_connected(
            &client,
            &[],
            Duration::from_secs(4),
        )
        .await;
        if !kb_relays.is_empty() {
            let targets: Vec<(RelayUrl, Vec<Filter>)> = kb_relays
                .into_iter()
                .map(|url| (url, vec![filter.clone()]))
                .collect();
            if let Ok(kb_events) = fetch(FetchTarget::Targeted(targets), FetchProfile::Discovery).await {
                events.extend(kb_events);
            }
        }
    }

    // Deduplicate addressable kind 30817 events by (pubkey, d-tag), keeping latest created_at.
    let mut by_coord: HashMap<(PublicKey, String), nostr::event::Event> = HashMap::new();
    for ev in events {
        let d = ev.tags.identifier().unwrap_or_default().to_string();
        let key = (ev.pubkey, d);
        match by_coord.get(&key) {
            Some(existing) if existing.created_at >= ev.created_at => {}
            _ => {
                by_coord.insert(key, ev);
            }
        }
    }
    let mut deduped: Vec<nostr::event::Event> = by_coord.into_values().collect();
    deduped.sort_by_key(|a| std::cmp::Reverse(a.created_at));
    Ok(deduped)
}

/// Fetch a live protocol specification event (`kind 30817` NIPs on Nostr OR `kind 30818`
/// wiki-hosted NKBIP) by `naddr`, preserving all `naddr` relay hints and falling back to
/// author outbox + knowledge/wiki specialty relays via [`fetch_event_by_id`].
pub async fn fetch_live_spec_event_by_naddr(
    naddr: &str,
) -> std::result::Result<Option<nostr::event::Event>, String> {
    use nostr::nips::nip19::Nip19;
    let clean = naddr.trim().strip_prefix("nostr:").unwrap_or(naddr.trim());
    let nip19 = Nip19::from_bech32(clean).map_err(|e| format!("Invalid naddr: {}", e))?;
    match nip19 {
        Nip19::Coordinate(nip19_coord) => {
            let kind_u16 = nip19_coord.coordinate.kind.as_u16();
            if kind_u16 != KIND_CUSTOM_NIP && kind_u16 != 30818 {
                return Err(format!(
                    "Invalid kind for specification event: expected {} or 30818, got {}",
                    KIND_CUSTOM_NIP, kind_u16,
                ));
            }
            let located = fetch_event_by_id(clean, FetchProfile::Std)
                .await
                .map_err(|e| e.to_string())?;
            Ok(located.map(|l| l.event))
        }
        _ => Err("Not a coordinate (naddr) identifier".to_string()),
    }
}

/// Fetch a specific custom NIP (`kind 30817`) by decoding an `naddr` identifier.
///
/// Uses [`fetch_event_by_id`] so `naddr` relay hints, author outbox relays, and
/// knowledge-base fallback relays are all honored with fail-closed validation.
pub async fn fetch_custom_nip_by_naddr(
    naddr: &str,
) -> std::result::Result<Option<nostr::event::Event>, String> {
    use nostr::nips::nip19::Nip19;
    let clean = naddr.trim().strip_prefix("nostr:").unwrap_or(naddr.trim());
    let nip19 = Nip19::from_bech32(clean).map_err(|e| format!("Invalid naddr: {}", e))?;
    match nip19 {
        Nip19::Coordinate(nip19_coord) => {
            let coord = nip19_coord.coordinate;
            if coord.kind != Kind::Custom(KIND_CUSTOM_NIP) {
                return Err(format!(
                    "Invalid kind for custom NIP: expected {}, got {}",
                    KIND_CUSTOM_NIP,
                    coord.kind.as_u16(),
                ));
            }
            let located = fetch_event_by_id(clean, FetchProfile::Std)
                .await
                .map_err(|e| e.to_string())?;
            Ok(located.map(|l| l.event))
        }
        _ => Err("Not a coordinate (naddr) identifier".to_string()),
    }
}
/// Publish a custom NIP as a kind 30817 addressable event, returning both the
/// queue tracking handle and the signed event so callers can immediately warm
/// `event_cache` and avoid a post-publish cold-load race.
pub async fn publish_custom_nip_with_event(
    title: String,
    content: String,
    identifier: String,
    related_kinds: Vec<u32>,
    options: Option<super::publish_options::PublishOptions>,
) -> std::result::Result<(PublishResult, nostr::event::Event), String> {
    let _client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    let identifier = identifier.trim();
    let title = title.trim();
    if identifier.is_empty() {
        return Err("Identifier (d-tag) cannot be empty".to_string());
    }
    if title.is_empty() {
        return Err("Title cannot be empty".to_string());
    }
    use nostr::event::{EventBuilder, Kind, Tag};
    let mut builder = EventBuilder::new(Kind::Custom(KIND_CUSTOM_NIP), &content)
        .tag(Tag::identifier(identifier))
        .tag(Tag::custom("title", vec![title]))
        .tag(Tag::custom("alt", vec![format!("Custom NIP proposal: {}", title)]));
    for kind in related_kinds {
        builder = builder.tag(Tag::custom("k", vec![kind.to_string()]));
    }
    if let Some(ref opts) = options {
        builder = builder.tags(opts.to_nostr_tags());
    }
    let (queue_id, event) = crate::stores::publish_queue::enqueue_builder_tracked(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("custom_nip".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to sign custom NIP: {}", e))?;
    crate::stores::event_cache::ingest_event(&event);
    let event_id = event.id.to_hex();
    let result = PublishResult::queued(queue_id, event_id);
    log::info!("Custom NIP queued: {}", result.event_id);
    Ok((result, event))
}
/// Publish a custom NIP as a kind 30817 addressable event with relay tracking
#[allow(dead_code)]
pub async fn publish_custom_nip_tracked(
    title: String,
    content: String,
    identifier: String,
    related_kinds: Vec<u32>,
) -> std::result::Result<PublishResult, String> {
    publish_custom_nip_with_event(title, content, identifier, related_kinds, None)
        .await
        .map(|(result, _)| result)
}
/// Publish a custom NIP as a kind 30817 addressable event
#[allow(dead_code)]
pub async fn publish_custom_nip(
    title: String,
    content: String,
    identifier: String,
    related_kinds: Vec<u32>,
) -> std::result::Result<String, String> {
    publish_custom_nip_with_event(title, content, identifier, related_kinds, None)
        .await
        .map(|(result, _)| result.event_id)
}
/// Generate an naddr for a custom NIP event
pub fn generate_custom_nip_naddr(
    pubkey: &PublicKey,
    identifier: &str,
    relays: Vec<String>,
) -> std::result::Result<String, String> {
    use nostr::nips::nip01::Coordinate;
    use nostr::nips::nip19::Nip19Coordinate;
    if identifier.trim().is_empty() {
        return Err("Identifier cannot be empty or whitespace".to_string());
    }
    let coordinate = Coordinate::new(Kind::Custom(KIND_CUSTOM_NIP), *pubkey).identifier(identifier);
    let mut failed_count = 0;
    let relay_urls: Vec<nostr::types::url::RelayUrl> = relays
        .iter()
        .filter_map(|r| match nostr::types::url::RelayUrl::parse(r) {
            Ok(url) => Some(url),
            Err(_) => {
                failed_count += 1;
                None
            }
        })
        .collect();
    if failed_count > 0 {
        log::warn!("{} relay URL(s) failed to parse for naddr", failed_count);
    }
    let nip19_coord = Nip19Coordinate::new(coordinate, relay_urls);
    nip19_coord
        .to_bech32()
        .map_err(|e| format!("Failed to generate naddr: {}", e))
}
/// Search custom NIPs using NIP-50 full-text search
///
/// Falls back to client-side filtering if NIP-50 returns empty.
/// Primary search uses NIP-50-capable relays (e.g., relay.nostr.band,
/// cache1.primal.net) for server-side full-text search.
pub async fn search_custom_nips(
    query: &str,
    limit: usize,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let timeout = Duration::from_secs(10);
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_CUSTOM_NIP))
        .search(query)
        .limit(limit);
    let mut results = fetch_events_aggregated(filter.clone(), timeout)
        .await
        .unwrap_or_default();

    // Also probe GOSSIP knowledge-base relays + client-side filter when NIP-50 is sparse.
    if results.len() < 5 {
        let query_lower = query.to_lowercase();
        let fallback_events = fetch_custom_nips(200, None).await.unwrap_or_default();
        for ev in fallback_events {
            let content_matches = ev.content.to_lowercase().contains(&query_lower);
            let title_matches = ev.tags.iter().any(|tag| {
                tag.kind() == "title"
                    && tag
                        .content()
                        .is_some_and(|t| t.to_lowercase().contains(&query_lower))
            });
            let d_matches = ev
                .tags
                .identifier()
                .is_some_and(|d| d.to_lowercase().contains(&query_lower));
            let kind_matches = ev.tags.iter().any(|tag| {
                tag.kind() == "k"
                    && tag
                        .content()
                        .is_some_and(|k| k.to_lowercase().contains(&query_lower))
            });
            if content_matches || title_matches || d_matches || kind_matches {
                results.push(ev);
            }
        }
    }

    // Addressable dedup by (pubkey, d-tag) keeping newest revision.
    let mut by_coord: HashMap<(PublicKey, String), nostr::event::Event> = HashMap::new();
    for ev in results {
        let d = ev.tags.identifier().unwrap_or_default().to_string();
        let key = (ev.pubkey, d);
        match by_coord.get(&key) {
            Some(existing) if existing.created_at >= ev.created_at => {}
            _ => {
                by_coord.insert(key, ev);
            }
        }
    }
    let mut deduped: Vec<nostr::event::Event> = by_coord.into_values().collect();
    deduped.sort_by_key(|a| std::cmp::Reverse(a.created_at));
    deduped.truncate(limit);
    Ok(deduped)
}
