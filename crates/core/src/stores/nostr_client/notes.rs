//! Text notes (kind 1)
//!
//! Publishing functions for text notes (NIP-01).
use super::fetching::get_client;
use super::signals::HAS_SIGNER;
use super::types::PublishResult;
use crate::utils::custom_emoji::build_custom_emoji_tags;
use crate::utils::mention_extractor::{create_mention_tags, extract_mentioned_pubkeys};
use dioxus::prelude::ReadableExt;
use nostr_sdk::prelude::*;
use std::collections::HashMap;
use std::sync::LazyLock;

static QUOTE_URI_RE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)nostr:(note1[a-z0-9]+|nevent1[a-z0-9]+|naddr1[a-z0-9]+)")
        .expect("valid NIP-18 quote URI regex")
});

/// Extract quote tags from content containing `nostr:` URIs (NIP-18 compliance).
///
/// Emits `q` tags via `Nip18Tag::Quote` / `Nip18Tag::QuoteAddress` for
/// `note1`/`nevent1`/`naddr1` references (matching case-insensitively),
/// deduplicated by canonical event ID or addressable coordinate while upgrading
/// earlier hint-less references when a later URI carries relay/author hints.
pub fn extract_quote_tags(content: &str) -> Vec<nostr::event::Tag> {
    use nostr::nips::nip01::Coordinate;
    use nostr::nips::nip18::Nip18Tag;
    use nostr::nips::nip19::Nip19;

    let mut quote_tags: Vec<Nip18Tag> = Vec::new();
    let mut canonical_index: HashMap<String, usize> = HashMap::new();

    for cap in QUOTE_URI_RE.captures_iter(content) {
        let Some(bech32_match) = cap.get(1) else {
            continue;
        };
        let bech32 = bech32_match.as_str();
        match Nip19::from_bech32(bech32) {
            Ok(Nip19::EventId(id)) => {
                let key = format!("e:{}", id.to_hex());
                if let std::collections::hash_map::Entry::Vacant(entry) = canonical_index.entry(key)
                {
                    entry.insert(quote_tags.len());
                    quote_tags.push(Nip18Tag::Quote {
                        id,
                        relay_hint: None,
                        public_key: None,
                    });
                }
            }
            Ok(Nip19::Event(nevent)) => {
                let key = format!("e:{}", nevent.event_id.to_hex());
                let relay_hint = nevent.relays.first().cloned();
                let public_key = nevent.author;
                if let Some(&idx) = canonical_index.get(&key) {
                    if let Some(Nip18Tag::Quote {
                        relay_hint: existing_relay,
                        public_key: existing_pk,
                        ..
                    }) = quote_tags.get_mut(idx)
                    {
                        if existing_relay.is_none() && relay_hint.is_some() {
                            *existing_relay = relay_hint;
                        }
                        if existing_pk.is_none() && public_key.is_some() {
                            *existing_pk = public_key;
                        }
                    }
                } else {
                    canonical_index.insert(key, quote_tags.len());
                    quote_tags.push(Nip18Tag::Quote {
                        id: nevent.event_id,
                        relay_hint,
                        public_key,
                    });
                }
            }
            Ok(Nip19::Coordinate(coord)) => {
                let coordinate = Coordinate::new(coord.kind, coord.public_key)
                    .identifier(coord.identifier.clone());
                let key = format!(
                    "a:{}:{}:{}",
                    coord.kind.as_u16(),
                    coord.public_key.to_hex(),
                    coord.identifier
                );
                let relay_hint = coord.relays.first().cloned();
                if let Some(&idx) = canonical_index.get(&key) {
                    if let Some(Nip18Tag::QuoteAddress {
                        relay_hint: existing_relay,
                        ..
                    }) = quote_tags.get_mut(idx)
                        && existing_relay.is_none()
                        && relay_hint.is_some()
                    {
                        *existing_relay = relay_hint;
                    }
                } else {
                    canonical_index.insert(key, quote_tags.len());
                    quote_tags.push(Nip18Tag::QuoteAddress {
                        coordinate,
                        relay_hint,
                    });
                }
            }
            Ok(_) => {}
            Err(e) => {
                log::debug!("Failed to parse nostr URI '{}': {}", bech32, e);
            }
        }
    }

    let tags: Vec<nostr::event::Tag> = quote_tags
        .into_iter()
        .map(nostr::event::Tag::from)
        .collect();
    log::debug!("Extracted {} quote tags from content", tags.len());
    tags
}
/// Publish a text note (kind 1 event) with relay feedback
/// Returns PublishResult with success/failure tracking per relay
pub async fn publish_note_tracked(
    content: String,
    tags: Vec<Vec<String>>,
    content_warning: Option<String>,
    is_protected: bool,
) -> std::result::Result<PublishResult, String> {
    let _client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    log::info!("Publishing note with {} characters", content.len());
    let mentioned_pubkeys = extract_mentioned_pubkeys(&content);
    let mut mention_tags = create_mention_tags(&mentioned_pubkeys);
    log::debug!(
        "Extracted {} mentions from content",
        mentioned_pubkeys.len()
    );
    let nostr_tags = super::types::convert_raw_tags(tags);
    mention_tags.extend(nostr_tags);
    let quote_tags = extract_quote_tags(&content);
    mention_tags.extend(quote_tags);
    let custom_emoji_tags = build_custom_emoji_tags(&content);
    mention_tags.extend(custom_emoji_tags);
    // NIP-92 imeta attachments: emit one tag per pending attachment whose
    // URL appears in the content (registry entries are consumed here).
    let imeta_raw = crate::stores::media::imeta::take_imeta_tags_for(&content);
    if !imeta_raw.is_empty() {
        log::debug!("Attaching {} imeta tag(s)", imeta_raw.len());
        mention_tags.extend(crate::stores::media::imeta::to_nostr_tags(imeta_raw));
    }
    if let Some(reason) = content_warning {
        mention_tags.push(nostr::event::Tag::custom(
            "content-warning",
            if reason.is_empty() { None } else { Some(reason) },
        ));
    }
    if is_protected {
        mention_tags.push(nostr::event::Tag::protected());
    }
    let mut seen_pubkeys = std::collections::HashSet::new();
    mention_tags.retain(|tag| {
        if tag.kind() == "p"
            && let Some(pk) = tag.content() {
                return seen_pubkeys.insert(pk.to_string());
            }
        true
    });
    let builder = nostr::event::EventBuilder::new(nostr::event::Kind::TextNote, &content).tags(mention_tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign note: {}", e))?;
    // Publish to the author's WRITE relays (`target_relays: None`);
    // `publish_queue::processor::propagate_via_gossip` delivers to mentioned
    // users' inbox relays after primary acceptance so offline mention relays
    // never block or skip the author's own WRITE relays.
    let queue_id = crate::stores::publish_queue::enqueue(
        event.clone(),
        crate::stores::publish_queue::types::QueueEventType::Note,
        None,
        std::collections::HashMap::new(),
    ).await;
    let result = PublishResult::queued_with_event(queue_id, event);
    log::info!("Note queued: {}", result.event_id);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::nips::nip01::Coordinate;
    use nostr::nips::nip19::{Nip19Coordinate, Nip19Event};

    #[test]
    fn extract_quote_tags_matches_case_insensitively_and_dedupes_canonical_ids_with_hint_upgrade() {
        let keys = Keys::generate();
        let author = keys.public_key();
        let event_id = EventId::from_slice(&[0x33; 32]).unwrap();
        let relay = RelayUrl::parse("wss://relay.example").unwrap();

        let note_bech32 = event_id.to_bech32().unwrap();
        let nevent_bech32 = Nip19Event::new(event_id)
            .author(author)
            .relays([relay.clone()])
            .to_bech32()
            .unwrap();
        let coord = Coordinate::new(Kind::LongFormTextNote, author).identifier("essay-1");
        let naddr_plain = Nip19Coordinate::new(coord.clone(), Vec::<RelayUrl>::new())
            .to_bech32()
            .unwrap();
        let naddr_hinted = Nip19Coordinate::new(coord.clone(), [relay.clone()])
            .to_bech32()
            .unwrap();

        let content = format!(
            "Look at NOSTR:{} and also nostr:{} plus NOSTR:{} and nostr:{}",
            note_bech32.to_ascii_uppercase(),
            nevent_bech32,
            naddr_plain.to_ascii_uppercase(),
            naddr_hinted,
        );

        let tags = extract_quote_tags(&content);
        assert_eq!(tags.len(), 2, "expected 1 deduped event quote + 1 deduped coord quote");

        // First tag: upgraded with relay hint and author pubkey from nevent1.
        let e_slice = tags[0].as_slice();
        assert_eq!(e_slice[0], "q");
        assert_eq!(e_slice[1], event_id.to_hex());
        assert_eq!(e_slice.get(2).map(String::as_str), Some(relay.as_str()));
        assert_eq!(e_slice.get(3).map(String::as_str), Some(author.to_hex().as_str()));

        // Second tag: upgraded with relay hint from second naddr1.
        let a_slice = tags[1].as_slice();
        assert_eq!(a_slice[0], "q");
        assert_eq!(a_slice[1], coord.to_string());
        assert_eq!(a_slice.get(2).map(String::as_str), Some(relay.as_str()));
    }
}
