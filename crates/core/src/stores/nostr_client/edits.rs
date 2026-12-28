use super::fetching::get_client;
use super::signals::HAS_SIGNER;
use super::types::PublishResult;
use crate::stores::relay;
use crate::utils::custom_emoji::build_custom_emoji_tags;
use crate::utils::mention_extractor::{create_mention_tags, extract_mentioned_pubkeys};
use dioxus::prelude::ReadableExt;
use nostr_sdk::prelude::*;

pub const KIND_NOTE_EDIT: u16 = 1010;

pub struct EditPublishResult {
    pub event: Event,
    pub publish: PublishResult,
}

fn extract_relay_hint(original_event: &Event) -> Option<RelayUrl> {
    for tag in original_event.tags.iter() {
        if let Ok(Nip10Tag::Event {
            relay_hint: Some(url),
            ..
        }) = Nip10Tag::try_from(tag)
        {
            return Some(url.clone());
        }
    }
    relay::nip65::get_write_relays()
        .first()
        .and_then(|url| RelayUrl::parse(url).ok())
}

pub async fn publish_edit(
    original_event: &Event,
    content: String,
    summary: Option<String>,
    notify_pubkey: Option<PublicKey>,
) -> std::result::Result<EditPublishResult, String> {
    let _client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    let original_event_id = original_event.id;
    log::info!(
        "Publishing edit for note {}",
        &original_event_id.to_hex()[..16.min(original_event_id.to_hex().len())]
    );
    let mentioned_pubkeys = extract_mentioned_pubkeys(&content);
    let mut mention_tags = create_mention_tags(&mentioned_pubkeys);
    let custom_emoji_tags = build_custom_emoji_tags(&content);
    mention_tags.extend(custom_emoji_tags);
    let quote_tags = super::notes::extract_quote_tags(&content);
    mention_tags.extend(quote_tags);
    let imeta_raw = crate::stores::media::imeta::take_imeta_tags_for(&content);
    if !imeta_raw.is_empty() {
        mention_tags.extend(crate::stores::media::imeta::to_nostr_tags(imeta_raw));
    }
    let mut seen_pubkeys = std::collections::HashSet::new();
    if let Some(ref notify) = notify_pubkey {
        seen_pubkeys.insert(notify.to_hex());
    }
    mention_tags.retain(|tag| {
        if tag.kind() == "p"
            && let Some(pk) = tag.content() {
                return seen_pubkeys.insert(pk.to_string());
            }
        true
    });
    let relay_hint = extract_relay_hint(original_event);
    let e_tag = Tag::from(Nip10Tag::Event {
        id: original_event_id,
        relay_hint,
        marker: None,
        public_key: None,
    });
    let mut builder = nostr::event::EventBuilder::new(Kind::Custom(KIND_NOTE_EDIT), &content)
        .tag(e_tag)
        .tag(nostr::event::Tag::custom("alt", vec!["Content Change Event"]))
        .tags(mention_tags);
    if let Some(ref sum) = summary {
        builder = builder.tag(nostr::event::Tag::custom("summary", [sum.as_str()]));
    }
    if let Some(ref notify) = notify_pubkey {
        builder = builder.tag(nostr::event::Tag::public_key(*notify));
    }
    let (queue_id, event) = crate::stores::publish_queue::enqueue_builder_tracked(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Edit,
    )
    .await
    .map_err(|e| format!("Failed to sign edit: {}", e))?;
    let event_id = event.id.to_hex();
    let publish = PublishResult::queued(queue_id, event_id);
    log::info!("Edit queued: {}", publish.event_id);
    Ok(EditPublishResult { event, publish })
}
