//! Reactions (kind 7)
//!
//! Publishing functions for reactions (NIP-25, NIP-30).
use super::fetching::get_client;
use super::signals::HAS_SIGNER;
use super::types::PublishResult;
use dioxus::prelude::ReadableExt;
use nostr_sdk::prelude::*;
/// Resolve a relay hint for reacting to `(event_id, author)` from `hint_index`.
fn resolve_reaction_relay_hint(
    target_event_id: &EventId,
    target_pubkey: &PublicKey,
) -> Option<RelayUrl> {
    crate::stores::relay::hint_index::hints_for_event(target_event_id)
        .into_iter()
        .chain(crate::stores::relay::hint_index::hints_for_pubkey(
            target_pubkey,
        ))
        .find_map(|u| RelayUrl::parse(&u).ok())
}

/// Publish a reaction (kind 7 event) with relay feedback
/// NIP-25: https://github.com/nostr-protocol/nips/blob/master/25.md
/// NIP-30: Custom emoji support via emoji_tag parameter
pub async fn publish_reaction_tracked(
    event_id: String,
    event_author: String,
    content: String,
    emoji_tag: Option<(String, String)>,
) -> std::result::Result<PublishResult, String> {
    publish_reaction_with_target_tracked(event_id, event_author, content, emoji_tag, None, None)
        .await
}

/// Publish a reaction (kind 7 event) with optional pre-resolved `target_kind` and
/// `target_coordinate` so `k`/`a` tags are never omitted even if the target event
/// is absent from the local database.
pub async fn publish_reaction_with_target_tracked(
    event_id: String,
    event_author: String,
    content: String,
    emoji_tag: Option<(String, String)>,
    target_kind: Option<Kind>,
    target_coordinate: Option<nostr::nips::nip01::Coordinate>,
) -> std::result::Result<PublishResult, String> {
    let client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    log::info!("Publishing reaction to event: {}", event_id);
    use nostr::event::{EventId, Tag};
    use nostr::key::PublicKey;
    use nostr::nips::nip01::Coordinate;
    use nostr::nips::nip25::ReactionTarget;
    use nostr::nips::nip30::Nip30Tag;
    use nostr::types::url::Url;
    let target_event_id =
        EventId::from_hex(&event_id).map_err(|e| format!("Invalid event ID: {}", e))?;
    let target_pubkey =
        PublicKey::parse(&event_author).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let (event_kind, event_coordinate) = if target_kind.is_some() || target_coordinate.is_some() {
        (target_kind, target_coordinate)
    } else if let Some(cached) = crate::stores::event_cache::peek_note(&target_event_id) {
        let ev = &cached.event;
        (Some(ev.kind), ev.coordinate())
    } else {
        match client.database().event_by_id(&target_event_id).await {
            Ok(Some(event)) => {
                let kind = Some(event.kind);
                let coordinate = if event.kind.is_addressable() {
                    event.tags.identifier().map(|id| Coordinate {
                        kind: event.kind,
                        public_key: event.pubkey,
                        identifier: id.to_string(),
                    })
                } else {
                    None
                };
                (kind, coordinate)
            }
            Ok(None) => {
                log::debug!("Event {} not found in DB for NIP-25 tags", event_id);
                (None, None)
            }
            Err(e) => {
                log::debug!("Failed to fetch event {} for NIP-25 tags: {}", event_id, e);
                (None, None)
            }
        }
    };
    let relay_hint = resolve_reaction_relay_hint(&target_event_id, &target_pubkey);
    let target = ReactionTarget {
        event_id: target_event_id,
        public_key: target_pubkey,
        coordinate: event_coordinate,
        kind: event_kind,
        relay_hint,
    };
    let mut builder = nostr::nips::nip25::ReactionBuilder::new(target, content).into_event_builder();
    if let Some((shortcode, url_str)) = emoji_tag {
        if let Ok(parsed_url) = Url::parse(&url_str) {
            match parsed_url.scheme() {
                "http" | "https" => {
                    builder = builder.tag(Tag::from(Nip30Tag::Emoji {
                        shortcode,
                        image_url: parsed_url,
                        emoji_set: None,
                    }));
                    log::info!("Added custom emoji tag to reaction");
                }
                scheme => {
                    log::warn!(
                        "Rejected emoji URL with invalid scheme '{}': {}",
                        scheme,
                        url_str
                    );
                }
            }
        } else {
            log::warn!("Failed to parse custom emoji URL: {}", url_str);
        }
    }
    let (queue_id, event) = crate::stores::publish_queue::enqueue_builder_tracked(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Reaction,
    )
    .await
    .map_err(|e| format!("Failed to sign reaction: {}", e))?;
    let event_id = event.id.to_hex();
    let result = PublishResult::queued(queue_id, event_id);
    log::info!("Reaction queued: {}", result.event_id);
    Ok(result)
}
/// Publish a reaction (kind 7 event) directly against a known [`Event`] so
/// addressable events (e.g. NIP-71 kind 34235/34236) always carry their `a`,
/// `e`, `p`, and `k` tags even before the target event lands in the local DB.
pub async fn publish_reaction_for_event_tracked(
    event: &Event,
    content: String,
    emoji_tag: Option<(String, String)>,
) -> std::result::Result<PublishResult, String> {
    let _client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    use nostr::event::Tag;
    use nostr::nips::nip25::ReactionTarget;
    use nostr::nips::nip30::Nip30Tag;
    use nostr::types::url::Url;

    let relay_hint = resolve_reaction_relay_hint(&event.id, &event.pubkey);
    let target = ReactionTarget::new(event, relay_hint);
    let mut builder = nostr::nips::nip25::ReactionBuilder::new(target, content).into_event_builder();
    if let Some((shortcode, url_str)) = emoji_tag {
        if let Ok(parsed_url) = Url::parse(&url_str) {
            match parsed_url.scheme() {
                "http" | "https" => {
                    builder = builder.tag(Tag::from(Nip30Tag::Emoji {
                        shortcode,
                        image_url: parsed_url,
                        emoji_set: None,
                    }));
                }
                scheme => {
                    log::warn!(
                        "Rejected emoji URL with invalid scheme '{}': {}",
                        scheme,
                        url_str
                    );
                }
            }
        } else {
            log::warn!("Failed to parse custom emoji URL: {}", url_str);
        }
    }
    let (queue_id, signed_event) = crate::stores::publish_queue::enqueue_builder_tracked(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Reaction,
    )
    .await
    .map_err(|e| format!("Failed to sign reaction: {}", e))?;
    Ok(PublishResult::queued(queue_id, signed_event.id.to_hex()))
}

/// Delete the current user's prior reaction(s) (`kind:7`) to `target_event_id`
/// via NIP-09 `kind:5` Event Deletion (instead of publishing `"-"` dislike to unlike).
/// Returns the queued deletion event ID if at least one prior reaction was found.
pub async fn delete_reaction_for_target_tracked(
    target_event_id: String,
) -> std::result::Result<Option<PublishResult>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot delete events.".to_string());
    }
    let me = super::polls::get_cached_pubkey()?;
    let target_id =
        EventId::from_hex(&target_event_id).map_err(|e| format!("Invalid event ID: {}", e))?;
    let filter = Filter::new()
        .author(me)
        .kind(Kind::Reaction)
        .event(target_id)
        .limit(20);
    let mut prior = client.database().query(filter.clone()).await.unwrap_or_default();
    if prior.is_empty()
        && let Ok(fetched) =
            super::facade::fetch(filter, super::facade::FetchProfile::Fast).await
    {
        prior.extend(fetched);
    }
    let ids_to_delete: Vec<EventId> = prior
        .into_iter()
        .filter(|ev| ev.pubkey == me && ev.kind == Kind::Reaction)
        .map(|ev| ev.id)
        .collect();
    if ids_to_delete.is_empty() {
        return Ok(None);
    }
    let mut tags: Vec<Tag> = ids_to_delete.into_iter().map(Tag::event).collect();
    tags.push(Tag::custom("k", vec![Kind::Reaction.as_u16().to_string()]));
    let builder = EventBuilder::new(Kind::EventDeletion, "").tags(tags);
    let (queue_id, signed_event) = crate::stores::publish_queue::enqueue_builder_tracked(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Reaction,
    )
    .await
    .map_err(|e| format!("Failed to sign reaction deletion: {}", e))?;
    Ok(Some(PublishResult::queued(
        queue_id,
        signed_event.id.to_hex(),
    )))
}

/// Delete the current user's prior reaction(s) (`kind:7`) to `event` via NIP-09
/// `kind:5` Event Deletion. Uses `known_reaction_id` immediately when already
/// hydrated; otherwise queries local DB + fast relays by BOTH `#e` and (for
/// addressable events such as `kind:34236` shorts) `#a`.
pub async fn delete_reaction_for_event_tracked(
    event: &nostr::event::Event,
    known_reaction_id: Option<EventId>,
) -> std::result::Result<Option<PublishResult>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot delete events.".to_string());
    }
    let me = super::polls::get_cached_pubkey()?;
    let mut ids_to_delete: Vec<EventId> = Vec::new();
    if let Some(known) = known_reaction_id {
        ids_to_delete.push(known);
    } else {
        let mut filters = vec![Filter::new()
            .author(me)
            .kind(Kind::Reaction)
            .event(event.id)
            .limit(20)];
        if let Some(coord) = event.coordinate() {
            let coord_str = format!(
                "{}:{}:{}",
                coord.kind.as_u16(),
                coord.public_key.to_hex(),
                coord.identifier
            );
            filters.push(
                Filter::new()
                    .author(me)
                    .kind(Kind::Reaction)
                    .custom_tag(nostr::filter::SingleLetterTag::LOWERCASE_A, coord_str)
                    .limit(20),
            );
        }
        let mut prior = Vec::new();
        for f in &filters {
            if let Ok(db_evs) = client.database().query(f.clone()).await {
                prior.extend(db_evs);
            }
        }
        if prior.is_empty()
            && let Ok(fetched) =
                super::facade::fetch(filters, super::facade::FetchProfile::Fast).await
        {
            prior.extend(fetched);
        }
        let mut seen = std::collections::HashSet::new();
        for ev in prior {
            if ev.pubkey == me && ev.kind == Kind::Reaction && seen.insert(ev.id) {
                ids_to_delete.push(ev.id);
            }
        }
    }
    if ids_to_delete.is_empty() {
        return Ok(None);
    }
    let mut request = nostr::nips::nip09::EventDeletionRequest::new();
    for id in ids_to_delete {
        request = request.id(id);
    }
    let builder = request
        .into_event_builder()
        .tag(Tag::custom("k", vec![Kind::Reaction.as_u16().to_string()]));
    let (queue_id, signed_event) = crate::stores::publish_queue::enqueue_builder_tracked(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Reaction,
    )
    .await
    .map_err(|e| format!("Failed to sign reaction deletion: {}", e))?;
    Ok(Some(PublishResult::queued(
        queue_id,
        signed_event.id.to_hex(),
    )))
}

/// Publish a reaction (kind 7 event) to another event
/// For relay feedback, use publish_reaction_tracked instead
pub async fn publish_reaction(
    event_id: String,
    event_author: String,
    content: String,
    emoji_tag: Option<(String, String)>,
) -> std::result::Result<String, String> {
    publish_reaction_tracked(event_id, event_author, content, emoji_tag)
        .await
        .map(|result| result.event_id)
}
