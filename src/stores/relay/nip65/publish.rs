#![allow(unused_imports)]
use super::super::nip51_lists;
use super::*;
#[cfg(feature = "web")]
use crate::platform::storage;
use crate::stores::nostr_client;
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use futures::StreamExt;
use nostr_sdk::prelude::{
    Client, EventBuilder, Filter, FromBech32, Kind, PublicKey, RelayCapabilities, RelayUrl,
    SubscriptionId, Tag,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
#[cfg(all(feature = "native", not(feature = "web")))]
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Publish relay list (kind 10002) using rust-nostr's EventBuilder
///
/// # Arguments
/// * `relays` - List of relay configurations to publish
/// * `client` - The Nostr client instance
pub async fn publish_relay_list(
    relays: Vec<RelayConfig>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing relay list with {} relays", relays.len());
    let tags: Vec<Tag> = relays
        .into_iter()
        .filter_map(|r| {
            let marker = match (r.read, r.write) {
                (true, true) => vec![r.url],
                (true, false) => vec![r.url, "read".to_string()],
                (false, true) => vec![r.url, "write".to_string()],
                (false, false) => return None,
            };
            Some(Tag::custom("r", marker))
        })
        .collect();
    let builder = EventBuilder::new(Kind::RelayList, "").tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::RelayList,
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    let event_id = event.id.to_hex();
    // Advertise the kind 10002 to indexer relays (NIP-65: spread to well-known
    // public indexers). Indexers are DISCOVERY-only and can't be reached via
    // the publish queue (which targets WRITE-flagged relays), so use the
    // dedicated ephemeral-publish helper.
    let _ = publish_event_to_indexers(&client, &event).await;
    Ok(event_id)
}
/// Publish DM relay list (kind 10050)
///
/// # Arguments
/// * `dm_relays` - List of DM inbox relay URLs to publish
/// * `client` - The Nostr client instance
pub async fn publish_dm_relay_list(
    dm_relays: Vec<String>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing DM relay list with {} relays", dm_relays.len());
    let tags: Vec<Tag> = dm_relays
        .into_iter()
        .map(|url| Tag::custom("relay", vec![url]))
        .collect();
    let builder = EventBuilder::new(Kind::from(10050), "").tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::RelayList,
    )
    .await
    .map_err(|e| format!("Failed to sign: {}", e))?;
    let event_id = event.id.to_hex();
    // Advertise kind 10050 to indexer relays so DM addressing can discover it.
    let _ = publish_event_to_indexers(&client, &event).await;
    Ok(event_id)
}

/// Publish search relays (kind 10007) as a NIP-51 private list.
///
/// Relay URLs are NIP-44-encrypted into `.content` (private-by-default,
/// per the community convention — other clients default these lists to private). Readers
/// still merge any legacy public-tag lists, so previously-published public
/// lists remain readable everywhere.
pub async fn publish_search_relays(
    relays: Vec<String>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing search relay list with {} relays", relays.len());
    nip51_lists::publish_private_relay_list(Kind::SearchRelays, relays, client, "Search relay list")
        .await
}
/// Publish blocked relays (kind 10006) as a NIP-51 private list
/// (NIP-44-encrypted content; see `publish_search_relays`).
pub async fn publish_blocked_relays(
    relays: Vec<String>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing blocked relay list with {} relays", relays.len());
    nip51_lists::publish_private_relay_list(
        Kind::BlockedRelays,
        relays,
        client,
        "Blocked relay list",
    )
    .await
}
/// Publish private outbox relays (kind 10013, NIP-37) as a NIP-51 private
/// list (NIP-44-encrypted content).
pub async fn publish_outbox_relays(
    relays: Vec<String>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing outbox relay list with {} relays", relays.len());
    nip51_lists::publish_private_relay_list(
        Kind::Custom(10013),
        relays,
        client,
        "Private outbox relay list",
    )
    .await
}
/// Publish favorite/feed relays (kind 10012) as a NIP-51 private list
/// (NIP-44-encrypted content).
pub async fn publish_favorite_relays(
    relays: Vec<String>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing favorite relay list with {} relays", relays.len());
    nip51_lists::publish_private_relay_list(
        Kind::Custom(10012),
        relays,
        client,
        "Favorite relay list",
    )
    .await
}
/// Publish indexer relays (kind 10086, community convention) as a NIP-51
/// private list (NIP-44-encrypted content).
///
/// Historically this gift-wrapped a rumor (NIP-59), which no standard client
/// could read; it now uses the same plain replaceable + encrypted-content
/// community shape.
pub async fn publish_indexer_relays(
    relays: Vec<String>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing indexer relay list with {} relays", relays.len());
    nip51_lists::publish_private_relay_list(
        Kind::Custom(10086),
        relays,
        client,
        "Indexer relay list",
    )
    .await
}
/// Publish proxy relays (kind 10087, community convention) as a NIP-51
/// private list (NIP-44-encrypted content).
pub async fn publish_proxy_relays(
    relays: Vec<String>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing proxy relay list with {} relays", relays.len());
    nip51_lists::publish_private_relay_list(
        Kind::Custom(10087),
        relays,
        client,
        "Proxy relay list",
    )
    .await
}
/// Publish broadcast relays (kind 10088, community convention) as a NIP-51
/// private list (NIP-44-encrypted content). The effective broadcast set is
/// the union of this list and the locally-stored broadcast relays.
pub async fn publish_broadcast_relays(
    relays: Vec<String>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing broadcast relay list with {} relays", relays.len());
    nip51_lists::publish_private_relay_list(
        Kind::Custom(10088),
        relays,
        client,
        "Broadcast relay list",
    )
    .await
}
/// Publish trusted relays (kind 10089, community convention) as a NIP-51
/// private list (NIP-44-encrypted content).
pub async fn publish_trusted_relays(
    relays: Vec<String>,
    client: Arc<Client>,
) -> Result<String, String> {
    log::info!("Publishing trusted relay list with {} relays", relays.len());
    nip51_lists::publish_private_relay_list(
        Kind::Custom(10089),
        relays,
        client,
        "Trusted relay list",
    )
    .await
}
