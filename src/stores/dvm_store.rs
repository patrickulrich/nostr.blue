//! NIP-90 Data Vending Machine (DVM) Store - Content Discovery Focus
//!
//! Provides state management for:
//! - DVM provider discovery (kind 31990 with #k=5300)
//! - Content discovery requests (kind 5300)
//! - Feed response parsing (kind 6300)
use crate::stores::nostr_client;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event, EventId, Filter, Kind, PublicKey, Tag, Timestamp};

use url::Url;
/// Content discovery job kind (NIP-90)
pub const KIND_CONTENT_DISCOVERY: u16 = 5300;
/// Content discovery result kind (5300 + 1000)
pub const KIND_CONTENT_DISCOVERY_RESULT: u16 = 6300;
/// NIP-89 Handler information / DVM announcement
pub const KIND_APP_HANDLER: u16 = 31990;
/// Default content discovery DVM
pub const DEFAULT_CONTENT_DVM: &str =
    "0d9ec486275b70f0c4faec277fc4c63b9f14cb1ca1ec029f7d76210e957e5257";
/// Relays known to have DVM providers
const DVM_RELAYS: &[&str] = &[
    "wss://relay.damus.io",
    "wss://nos.lol",
    "wss://nostr.wine",
    "wss://relay.primal.net",
];
/// DVM Service Provider (parsed from kind 31990)
#[derive(Clone, Debug, PartialEq)]
pub struct DvmProvider {
    pub pubkey: PublicKey,
    pub event_id: EventId,
    pub name: String,
    pub about: Option<String>,
    pub picture: Option<String>,
    pub created_at: Timestamp,
}
impl DvmProvider {
    /// Parse from a kind 31990 event with k=5300 tag
    pub fn from_event(event: &Event) -> Option<Self> {
        if event.kind.as_u16() != KIND_APP_HANDLER {
            return None;
        }
        let has_content_discovery = event.tags.iter().any(|tag| {
            let slice = tag.as_slice();
            slice.len() >= 2 && slice[0] == "k" && slice[1] == "5300"
        });
        if !has_content_discovery {
            return None;
        }
        let metadata: serde_json::Value =
            serde_json::from_str(&event.content).unwrap_or(serde_json::Value::Null);
        Some(Self {
            pubkey: event.pubkey,
            event_id: event.id,
            name: metadata
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("Unknown DVM")
                .to_string(),
            about: metadata
                .get("about")
                .and_then(|v| v.as_str())
                .map(String::from),
            picture: metadata
                .get("picture")
                .or_else(|| metadata.get("image"))
                .and_then(|v| v.as_str())
                .filter(|url_str| {
                    Url::parse(url_str)
                        .map(|url| url.scheme() == "https" || url.scheme() == "http")
                        .unwrap_or(false)
                })
                .map(String::from),
            created_at: event.created_at,
        })
    }
}
/// Selected DVM provider pubkey (None = use default)
pub static SELECTED_DVM_PROVIDER: GlobalSignal<Option<PublicKey>> = Signal::global(|| None);
/// Available content discovery DVM providers
pub static DVM_PROVIDERS: GlobalSignal<Vec<DvmProvider>> = Signal::global(Vec::new);
/// Current feed events from DVM response
pub static DVM_FEED_EVENTS: GlobalSignal<Vec<Event>> = Signal::global(Vec::new);
/// Loading state for feed
pub static DVM_FEED_LOADING: GlobalSignal<bool> = Signal::global(|| false);
/// Loading state for providers
pub static DVM_PROVIDERS_LOADING: GlobalSignal<bool> = Signal::global(|| false);
/// Error message if any
pub static DVM_FEED_ERROR: GlobalSignal<Option<String>> = Signal::global(|| None);
/// Last request event ID (for response matching)
pub static DVM_LAST_REQUEST_ID: GlobalSignal<Option<EventId>> = Signal::global(|| None);
/// Discover content discovery DVM providers (kind 31990 with #k=5300)
async fn dvm_query_target(
    client: &nostr_sdk::client::Client,
    filter: Filter,
) -> nostr_client::FetchTarget {
    let dvm_strs: Vec<String> = DVM_RELAYS.iter().map(|s| (*s).to_string()).collect();
    let mut urls =
        crate::stores::relay::coverage::ensure_gossip_relays_connected(client, &dvm_strs).await;
    let read_relays = client
        .relays()
        .with_capabilities(nostr_sdk::relay::RelayCapabilities::READ)
        .await;
    for (url, relay) in read_relays {
        if relay.status().is_connected() && !urls.contains(&url) {
            urls.push(url);
        }
    }
    if urls.is_empty() {
        nostr_client::FetchTarget::Auto(vec![filter])
    } else {
        nostr_client::FetchTarget::Targeted(
            urls.into_iter().map(|u| (u, vec![filter.clone()])).collect(),
        )
    }
}

pub async fn discover_content_dvms() -> Result<Vec<DvmProvider>, String> {
    {
        let mut loading = DVM_PROVIDERS_LOADING.write();
        if *loading {
            return Ok(DVM_PROVIDERS.read().clone());
        }
        *loading = true;
    }
    let client = nostr_client::get_client().ok_or_else(|| {
        *DVM_PROVIDERS_LOADING.write() = false;
        "Client not initialized".to_string()
    })?;
    nostr_client::ensure_relays_ready(&client).await;
    let filter = Filter::new()
        .kind(Kind::from(KIND_APP_HANDLER))
        .custom_tag(
            nostr::filter::SingleLetterTag::LOWERCASE_K,
            "5300",
        )
        .limit(100);
    let target = dvm_query_target(&client, filter).await;
    log::info!("Discovering content discovery DVMs (kind 31990 with #k=5300)");
    let events = nostr_client::fetch_with_client(
        &client,
        target,
        nostr_client::FetchProfile::Slow,
    )
    .await
    .map_err(|e| {
        *DVM_PROVIDERS_LOADING.write() = false;
        format!("Failed to fetch DVMs: {}", e)
    })?;
    log::info!(
        "Fetched {} potential content discovery DVM events",
        events.len()
    );
    let mut providers: Vec<DvmProvider> = events
        .into_iter()
        .filter_map(|event| DvmProvider::from_event(&event))
        .collect();
    providers.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    let mut seen_pubkeys = std::collections::HashSet::new();
    providers.retain(|p| seen_pubkeys.insert(p.pubkey));
    log::info!("Found {} unique content discovery DVMs", providers.len());
    *DVM_PROVIDERS.write() = providers.clone();
    *DVM_PROVIDERS_LOADING.write() = false;
    Ok(providers)
}
/// Request content feed from DVM (kind 5300 → 6300)
pub async fn request_content_feed(provider: Option<PublicKey>) -> Result<Vec<Event>, String> {
    *DVM_FEED_LOADING.write() = true;
    *DVM_FEED_ERROR.write() = None;
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let target_pubkey = provider.unwrap_or_else(|| {
        PublicKey::from_hex(DEFAULT_CONTENT_DVM).expect("Invalid DEFAULT_CONTENT_DVM constant")
    });
    log::info!(
        "Requesting content discovery from DVM: {}",
        target_pubkey.to_hex()
    );
    let tags = vec![Tag::public_key(target_pubkey)];
    let builder = nostr::event::EventBuilder::new(Kind::from(KIND_CONTENT_DISCOVERY), "").tags(tags);
    if !*nostr_client::HAS_SIGNER.read() {
        log::info!("No signer available, fetching recent DVM results instead");
        return fetch_recent_dvm_results(target_pubkey).await;
    }
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| {
            *DVM_FEED_EVENTS.write() = Vec::new();
            *DVM_FEED_LOADING.write() = false;
            *DVM_FEED_ERROR.write() = Some(format!("Failed to submit job: {}", e));
            format!("Failed to submit job: {}", e)
        })?;
    let request_id = event.id;
    let mut target_relays = crate::stores::relay::get_write_relays();
    for relay_url in DVM_RELAYS {
        if !target_relays
            .iter()
            .any(|r| r.trim_end_matches('/') == relay_url.trim_end_matches('/'))
        {
            target_relays.push((*relay_url).to_string());
        }
    }
    let mut metadata = std::collections::HashMap::new();
    metadata.insert(
        crate::stores::publish_queue::processor::ALLOW_WRITE_FALLBACK.to_string(),
        "1".to_string(),
    );
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("dvm".to_string()),
        Some(target_relays),
        metadata,
    )
    .await;
    log::info!(
        "Content discovery request submitted: {}",
        request_id.to_hex()
    );
    *DVM_LAST_REQUEST_ID.write() = Some(request_id);
    let response_filter = Filter::new()
        .kind(Kind::from(KIND_CONTENT_DISCOVERY_RESULT))
        .event(request_id)
        .author(target_pubkey)
        .limit(1);
    let mut attempts = 0;
    let max_attempts = 30;
    loop {
        attempts += 1;
        if attempts > max_attempts {
            *DVM_FEED_EVENTS.write() = Vec::new();
            *DVM_FEED_LOADING.write() = false;
            *DVM_FEED_ERROR.write() = Some("DVM response timeout".to_string());
            return Err("DVM response timeout - no response received".to_string());
        }
        crate::platform::timer::sleep_ms(1000).await;
        let response_target = dvm_query_target(&client, response_filter.clone()).await;
        if let Ok(responses) = nostr_client::fetch_with_client(
            &client,
            response_target,
            nostr_client::FetchProfile::Fast,
        )
        .await
            && let Some(response) = responses.into_iter().next() {
                log::info!("Received DVM response: {}", response.id.to_hex());
                let feed_events = parse_feed_response(&response, &client).await?;
                *DVM_FEED_EVENTS.write() = feed_events.clone();
                *DVM_FEED_LOADING.write() = false;
                return Ok(feed_events);
            }
        log::debug!(
            "Waiting for DVM response... attempt {}/{}",
            attempts,
            max_attempts
        );
    }
}
/// Fetch recent results from a DVM (fallback when not signed in)
async fn fetch_recent_dvm_results(dvm_pubkey: PublicKey) -> Result<Vec<Event>, String> {
    let client = nostr_client::get_client().ok_or_else(|| {
        *DVM_FEED_EVENTS.write() = Vec::new();
        *DVM_FEED_LOADING.write() = false;
        *DVM_FEED_ERROR.write() = Some("Client not initialized".to_string());
        "Client not initialized".to_string()
    })?;
    let filter = Filter::new()
        .kind(Kind::from(KIND_CONTENT_DISCOVERY_RESULT))
        .author(dvm_pubkey)
        .limit(1);
    let target = dvm_query_target(&client, filter).await;
    let responses = nostr_client::fetch_with_client(
        &client,
        target,
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| {
            *DVM_FEED_EVENTS.write() = Vec::new();
            *DVM_FEED_LOADING.write() = false;
            *DVM_FEED_ERROR.write() = Some(format!("Failed to fetch DVM results: {}", e));
            format!("Failed to fetch DVM results: {}", e)
        })?;
    if let Some(response) = responses.into_iter().next() {
        let feed_events = parse_feed_response(&response, &client).await?;
        *DVM_FEED_EVENTS.write() = feed_events.clone();
        *DVM_FEED_LOADING.write() = false;
        return Ok(feed_events);
    }
    *DVM_FEED_EVENTS.write() = Vec::new();
    *DVM_FEED_LOADING.write() = false;
    *DVM_FEED_ERROR.write() = Some("No DVM results found".to_string());
    Err("No DVM results found".to_string())
}
/// Parse kind 6300 response to fetch referenced events
async fn parse_feed_response(
    response: &Event,
    client: &nostr_sdk::client::Client,
) -> Result<Vec<Event>, String> {
    let json_tags: Vec<Vec<String>> =
        serde_json::from_str(&response.content).unwrap_or_else(|_| {
            response
                .tags
                .iter()
                .filter_map(|tag| {
                    let parts: Vec<String> = tag.as_slice().iter().map(|s| s.to_string()).collect();
                    if parts.first().map(|s| s.as_str()) == Some("e") {
                        Some(parts)
                    } else {
                        None
                    }
                })
                .collect()
        });
    let event_ids: Vec<EventId> = json_tags
        .iter()
        .filter_map(|tag| {
            if tag.first().map(|s| s.as_str()) == Some("e") {
                tag.get(1).and_then(|id| EventId::from_hex(id).ok())
            } else {
                None
            }
        })
        .collect();
    log::info!("DVM response contains {} event references", event_ids.len());
    if event_ids.is_empty() {
        return Ok(Vec::new());
    }
    let filter = Filter::new().ids(event_ids.clone()).limit(event_ids.len());
    let events = nostr_client::fetch_with_client(
        client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch feed events: {}", e))?;
    let mut event_vec: Vec<Event> = events;
    event_vec.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    log::info!(
        "Fetched {} feed events from DVM recommendation",
        event_vec.len()
    );
    Ok(event_vec)
}
/// Set selected DVM provider
pub fn set_selected_provider(pubkey: Option<PublicKey>) {
    *SELECTED_DVM_PROVIDER.write() = pubkey;
}
/// Clear feed state (for refresh)
pub fn clear_feed() {
    *DVM_FEED_EVENTS.write() = Vec::new();
    *DVM_FEED_ERROR.write() = None;
    *DVM_FEED_LOADING.write() = false;
    *DVM_LAST_REQUEST_ID.write() = None;
}
