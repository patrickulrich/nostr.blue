//! Reposts (kind 6)
//!
//! Publishing functions for reposts (NIP-18).
use super::fetching::{fetch_events_from_relays, get_client};
use super::signals::HAS_SIGNER;
use super::types::PublishResult;
use dioxus::prelude::ReadableExt;
use nostr_sdk::prelude::*;
/// Publish a repost (kind 6 event) with relay feedback
/// NIP-18: https://github.com/nostr-protocol/nips/blob/master/18.md
pub async fn publish_repost_tracked(
    event_id: String,
    relay_url: Option<String>,
) -> std::result::Result<PublishResult, String> {
    let client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    log::info!("Publishing repost of event: {}", event_id);
    use nostr::event::{EventId};
    use nostr::types::url::{RelayUrl};
    let target_event_id =
        EventId::parse(&event_id).map_err(|e| format!("Invalid event ID: {}", e))?;
    let event = match client.database().event_by_id(&target_event_id).await {
        Ok(Some(ev)) => ev,
        Ok(None) | Err(_) => {
            log::debug!("Event {} not in local DB, fetching from relays", event_id);
            let filter = nostr::filter::Filter::new().id(target_event_id);
            let events = fetch_events_from_relays(filter, std::time::Duration::from_secs(5))
                .await
                .map_err(|e| format!("Failed to fetch event {} from relays: {}", event_id, e))?;
            events
                .into_iter()
                .next()
                .ok_or_else(|| format!("Event not found locally or on relays: {}", event_id))?
        }
    };
    if event.is_protected() {
        return Err("Protected events (NIP-70) cannot be reposted.".to_string());
    }
    let write_relay_urls: Vec<RelayUrl> = client
        .relays()
        .with_capabilities(RelayCapabilities::WRITE)
        .await
        .into_keys()
        .collect();
    let relay = relay_url
        .as_deref()
        .and_then(|u| RelayUrl::parse(u).ok())
        .or_else(|| {
            crate::stores::relay::hint_index::hints_for_event(&event.id)
                .into_iter()
                .find_map(|u| RelayUrl::parse(&u).ok())
        })
        .or_else(|| {
            crate::stores::relay::hint_index::hints_for_pubkey(&event.pubkey)
                .into_iter()
                .find_map(|u| RelayUrl::parse(&u).ok())
        })
        .or_else(|| write_relay_urls.first().cloned());
    if relay.is_none() {
        log::warn!(
            "No relay hint available for repost of {}",
            event.id.to_hex()
        );
    }
    let mut repost_builder = nostr::nips::nip18::RepostBuilder::new(&event);
    if let Some(relay_url) = relay {
        repost_builder = repost_builder.relay_url(relay_url);
    }
    let builder = repost_builder.into_event_builder();
    let signed_event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign repost: {}", e))?;
    let event_id = signed_event.id.to_hex();
    let queue_id = crate::stores::publish_queue::enqueue(
        signed_event,
        crate::stores::publish_queue::types::QueueEventType::Repost,
        None,
        std::collections::HashMap::new(),
    ).await;
    let result = PublishResult::queued(queue_id, event_id);
    log::info!("Repost queued: {}", result.event_id);
    Ok(result)
}
/// Publish a repost directly against an in-hand [`Event`].
///
/// Automatically produces `Kind::GenericRepost` (16) for non-kind-1 events
/// (such as NIP-71 videos `21/22/34235/34236`), emits `a`, `e`, `p`, and `k`
/// tags, and honors NIP-70 protected events without requiring a DB round-trip.
pub async fn publish_repost_for_event_tracked(
    event: &Event,
    relay_url: Option<String>,
) -> std::result::Result<PublishResult, String> {
    let client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    if event.is_protected() {
        return Err("Protected events (NIP-70) cannot be reposted.".to_string());
    }
    use nostr::types::url::RelayUrl;
    let write_relay_urls: Vec<RelayUrl> = client
        .relays()
        .with_capabilities(RelayCapabilities::WRITE)
        .await
        .into_keys()
        .collect();
    let relay = relay_url
        .as_deref()
        .and_then(|u| RelayUrl::parse(u).ok())
        .or_else(|| {
            crate::stores::relay::hint_index::hints_for_event(&event.id)
                .into_iter()
                .find_map(|u| RelayUrl::parse(&u).ok())
        })
        .or_else(|| {
            crate::stores::relay::hint_index::hints_for_pubkey(&event.pubkey)
                .into_iter()
                .find_map(|u| RelayUrl::parse(&u).ok())
        })
        .or_else(|| write_relay_urls.first().cloned());
    let mut repost_builder = nostr::nips::nip18::RepostBuilder::new(event);
    if let Some(relay_url) = relay {
        repost_builder = repost_builder.relay_url(relay_url);
    }
    let builder = repost_builder.into_event_builder();
    let signed_event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign repost: {}", e))?;
    let event_id = signed_event.id.to_hex();
    let queue_id = crate::stores::publish_queue::enqueue(
        signed_event,
        crate::stores::publish_queue::types::QueueEventType::Repost,
        None,
        std::collections::HashMap::new(),
    )
    .await;
    Ok(PublishResult::queued(queue_id, event_id))
}

/// Publish a repost (kind 6 event) of another event
/// For relay feedback, use publish_repost_tracked instead
pub async fn publish_repost(
    event_id: String,
    relay_url: Option<String>,
) -> std::result::Result<String, String> {
    publish_repost_tracked(event_id, relay_url)
        .await
        .map(|result| result.event_id)
}
/// Delete a repost event (Kind 6 or Kind 16) using NIP-09 Event Deletion.
/// Looks up the repost's actual kind in the local DB when available so kind-16
/// generic reposts emit `["k", "16"]` instead of hardcoded `"6"`.
pub async fn delete_repost(repost_event_id: String) -> std::result::Result<(), String> {
    delete_repost_with_fallback_kind(repost_event_id, nostr::event::Kind::Repost).await
}

/// Delete a repost event using NIP-09 Event Deletion, falling back to
/// `fallback_kind` (e.g. `Kind::GenericRepost` for NIP-71 videos) when the
/// repost event is not present in the local database.
pub async fn delete_repost_with_fallback_kind(
    repost_event_id: String,
    fallback_kind: nostr::event::Kind,
) -> std::result::Result<(), String> {
    let client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot delete events.".to_string());
    }
    log::info!("Deleting repost: {}", repost_event_id);
    let event_id = nostr::event::EventId::parse(&repost_event_id)
        .map_err(|e| format!("Invalid event ID: {}", e))?;
    let actual_kind = client
        .database()
        .event_by_id(&event_id)
        .await
        .ok()
        .flatten()
        .map(|ev| ev.kind)
        .unwrap_or(fallback_kind);
    use nostr::nips::nip09::EventDeletionRequest;
    let request = EventDeletionRequest::new().id(event_id);
    let builder = request.into_event_builder().tag(nostr::event::Tag::custom(
        "k",
        vec![actual_kind.as_u16().to_string()],
    ));
    let signed_event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign deletion: {}", e))?;
    crate::stores::publish_queue::enqueue(
        signed_event,
        crate::stores::publish_queue::types::QueueEventType::Repost,
        None,
        std::collections::HashMap::new(),
    )
    .await;
    log::info!("Repost deletion queued");
    Ok(())
}
