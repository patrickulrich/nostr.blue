//! Metadata (kind 0)
//!
//! Functions for publishing profile metadata (NIP-01).
use super::types::PublishResult;
use super::{get_client, HAS_SIGNER};
use dioxus::prelude::ReadableExt;
use nostr_sdk::prelude::*;
/// Publish profile metadata (Kind 0) with optional extra event tags (e.g.
/// `["clink_offer", "noffer1..."]`) and relay feedback.
pub async fn publish_metadata_with_extra_tags(
    metadata: Metadata,
    extra_tags: Vec<Tag>,
) -> std::result::Result<PublishResult, String> {
    let client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer available".to_string());
    }
    log::info!("Publishing profile metadata");
    let mut builder = metadata.into_event_builder();
    if !extra_tags.is_empty() {
        builder = builder.tags(extra_tags);
    }
    let (queue_id, event) = crate::stores::publish_queue::enqueue_builder_tracked(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Profile,
    )
    .await
    .map_err(|e| format!("Failed to sign metadata: {}", e))?;
    let event_id = event.id.to_hex();
    // Advertise the user's own kind 0 to the indexer relays so other clients
    // can discover the profile. Indexers are DISCOVERY-only (can't be written
    // via the normal publish queue, which targets WRITE-flagged relays), so we
    // use the dedicated ephemeral-publish helper. NIP-65 recommends spreading
    // self-data to well-known public indexers.
    let _ = crate::stores::relay::nip65::publish_event_to_indexers(&client, &event).await;
    let result = PublishResult::queued(queue_id, event_id);
    log::info!("Metadata queued: {}", result.event_id);
    Ok(result)
}

/// Publish profile metadata (Kind 0) with relay feedback
///
/// Updates the user's Nostr profile with the provided metadata
pub async fn publish_metadata_tracked(
    metadata: Metadata,
) -> std::result::Result<PublishResult, String> {
    publish_metadata_with_extra_tags(metadata, Vec::new()).await
}
/// Publish profile metadata (Kind 0)
/// For relay feedback, use publish_metadata_tracked instead
pub async fn publish_metadata(metadata: Metadata) -> std::result::Result<String, String> {
    publish_metadata_tracked(metadata)
        .await
        .map(|result| result.event_id)
}
