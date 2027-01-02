use nostr::event::{Event, Kind};
/// Check if an event is a repost (Kind 6 or Kind 16)
pub fn is_repost(event: &Event) -> bool {
    event.kind == Kind::Repost || event.kind == Kind::GenericRepost
}
/// Validate that `original` is a permissible, signature-valid, unexpired target
/// for `repost` (used by both inline NIP-18 unwrapping and empty-content relay
/// hydration so both paths enforce identical rules).
pub fn validate_repost_target(repost: &Event, original: &Event) -> Result<(), String> {
    if !is_repost(repost) {
        return Err(format!(
            "Event is not a repost (kind {})",
            repost.kind.as_u16()
        ));
    }
    original
        .verify()
        .map_err(|e| format!("Reposted event failed signature verification: {}", e))?;
    if original.is_protected() {
        return Err("Protected event (NIP-70) cannot be reposted".to_string());
    }
    if nostrblue_protocol::event::is_event_expired_at(
        original,
        crate::platform::timestamp::now_secs(),
    ) {
        return Err("Reposted event has expired (NIP-40)".to_string());
    }
    if let Some(expected_id) = repost_original_ref(repost)
        && original.id != expected_id
    {
        return Err(format!(
            "Reposted event id {} does not match repost e-tag {}",
            original.id, expected_id
        ));
    }
    if repost.kind == Kind::Repost && original.kind != Kind::TextNote {
        return Err(format!(
            "Kind 6 repost referenced non-text-note kind {}",
            original.kind.as_u16()
        ));
    }
    if repost.kind == Kind::GenericRepost {
        // Reject private/sensitive event kinds from being unwrapped as public reposts.
        match original.kind.as_u16() {
            4 | 13 | 1059 | 7375 | 17375 | 30078 => {
                return Err(format!(
                    "Kind 16 repost cannot reference sensitive kind {}",
                    original.kind.as_u16()
                ));
            }
            _ => {}
        }
        // Per NIP-18, if a `k` tag is present, it must match the target event's kind.
        if let Some(k_str) = repost
            .tags
            .iter()
            .find(|t| t.kind() == "k")
            .and_then(|t| t.content())
            && let Ok(expected_kind) = k_str.parse::<u16>()
            && original.kind.as_u16() != expected_kind
        {
            return Err(format!(
                "Kind 16 repost k-tag ({}) does not match target kind ({})",
                expected_kind,
                original.kind.as_u16()
            ));
        }
    }
    Ok(())
}

/// Extract and cryptographically verify the original event embedded in a
/// NIP-18 repost's content field.
///
/// Rejects forged or corrupted embedded JSON (via `Event::verify`), expired
/// NIP-40 originals, kind/k-tag mismatches, sensitive kinds, and any embedded
/// event whose ID disagrees with the repost's `e` tag. Callers fall back to
/// hydrating by [`repost_original_ref`] when extraction fails.
pub fn extract_reposted_event(repost: &Event) -> Result<Event, String> {
    if !is_repost(repost) {
        return Err(format!(
            "Event is not a repost (kind {})",
            repost.kind.as_u16()
        ));
    }
    let original = Event::from_json(&repost.content)
        .map_err(|e| format!("Failed to parse repost content as event JSON: {}", e))?;
    validate_repost_target(repost, &original)?;
    Ok(original)
}
/// The `e`-tag reference to the original event of a repost whose `content`
/// does not embed it.
///
/// NIP-18: the `content` of a kind-6/16 repost "should contain the
/// stringified JSON of the reposted note" but "may also be empty" — the `e`
/// tag is the required, authoritative reference (emitted by several clients).
/// Callers use this only after [`extract_reposted_event`] failed — the
/// classifier's drop condition for reposts — to hydrate the original by id
/// (see `feeds::repost_hydration`).
pub fn repost_original_ref(repost: &Event) -> Option<nostr::event::EventId> {
    if !is_repost(repost) {
        return None;
    }
    // NIP-18: take the last `e` tag when multiple `e` tags appear.
    repost.tags.event_ids().last()
}

/// Extract the optional `a`-tag addressable coordinate + inline relay hint
/// from a NIP-18 kind-16 generic repost.
pub fn repost_original_coordinate(
    repost: &Event,
) -> Option<(nostr::nips::nip01::Coordinate, Option<String>)> {
    if repost.kind != Kind::GenericRepost {
        return None;
    }
    for tag in repost.tags.iter().rev() {
        let slice = tag.as_slice();
        if slice.first().map(String::as_str) == Some("a")
            && let Some(raw) = slice.get(1)
            && let Ok(coord) = nostr::nips::nip01::Coordinate::parse(raw)
        {
            let hint = slice
                .get(2)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            return Some((coord, hint));
        }
    }
    None
}

/// Extract the inline `slice[2]` relay hint from the repost's target `e` or `a` tag.
pub fn repost_original_relay_hint(repost: &Event) -> Option<String> {
    if !is_repost(repost) {
        return None;
    }
    for tag in repost.tags.iter().rev() {
        let slice = tag.as_slice();
        if matches!(slice.first().map(String::as_str), Some("e" | "a"))
            && let Some(hint) = slice.get(2).map(|s| s.trim()).filter(|s| !s.is_empty())
        {
            return Some(hint.to_string());
        }
    }
    None
}
/// Represents a feed item: an original post, a repost, or a composite
/// interaction cluster.
///
/// This is a re-export from `crate::feeds::types::FeedItem` for backward
/// compatibility. The canonical definition lives in `feeds/types.rs`.
/// New code should import from `crate::feeds::types` directly.
pub use crate::feeds::types::FeedItem;
/// Expand events to include original authors from reposts for metadata prefetching.
/// For each repost, includes both the repost event and the original event so that
/// metadata for both the reposter and original author can be prefetched.
/// Convert raw events into sorted FeedItems using the unified classifier
/// (`feeds::classify`) with Following rules: top-level posts only, comments
/// as topic-post roots, reposts unwrapped.
///
/// Kept as the historical entry point for callers that predate the
/// classifier; new call sites should use
/// [`crate::feeds::classify::classify_events`] with an explicit
/// [`crate::feeds::classify::FeedRules`].
pub fn process_events_to_feed_items(events: Vec<Event>) -> Vec<FeedItem> {
    crate::feeds::classify::classify_events(events, crate::feeds::classify::FeedRules::FOLLOWING)
}

pub fn expand_events_for_prefetch(events: &[Event]) -> Vec<Event> {
    events
        .iter()
        .flat_map(|e| {
            if is_repost(e) {
                match extract_reposted_event(e) {
                    Ok(original) => vec![e.clone(), original],
                    Err(_) => vec![e.clone()],
                }
            } else {
                vec![e.clone()]
            }
        })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr_sdk::prelude::{EventBuilder, Keys, PublicKey, Timestamp};
    fn test_keys() -> Keys {
        Keys::generate()
    }
    fn create_test_event(kind: Kind, content: &str) -> Event {
        let keys = test_keys();
        EventBuilder::new(kind, content)
            .finalize(&keys)
            .unwrap()
    }
    #[test]
    fn test_is_repost_kind_6() {
        let repost = create_test_event(Kind::Repost, "");
        assert!(is_repost(&repost));
    }
    #[test]
    fn test_is_repost_kind_16() {
        let repost = create_test_event(Kind::GenericRepost, "");
        assert!(is_repost(&repost));
    }
    #[test]
    fn test_is_repost_text_note() {
        let note = create_test_event(Kind::TextNote, "Hello world");
        assert!(!is_repost(&note));
    }
    #[test]
    fn test_extract_reposted_event_success() {
        let original = create_test_event(Kind::TextNote, "Original post content");
        let original_json = original.as_json();
        let repost = create_test_event(Kind::Repost, &original_json);
        let extracted = extract_reposted_event(&repost).unwrap();
        assert_eq!(extracted.content, "Original post content");
        assert_eq!(extracted.kind, Kind::TextNote);
    }
    #[test]
    fn test_extract_reposted_event_not_a_repost() {
        let note = create_test_event(Kind::TextNote, "Not a repost");
        let result = extract_reposted_event(&note);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("not a repost"));
    }
    #[test]
    fn test_extract_reposted_event_invalid_json() {
        let repost = create_test_event(Kind::Repost, "not valid json");
        let result = extract_reposted_event(&repost);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("Failed to parse"));
    }
    #[test]
    fn test_extract_reposted_event_rejects_forged_signature() {
        let original = create_test_event(Kind::TextNote, "Authentic content");
        let forged_json = original
            .as_json()
            .replace("Authentic content", "Forged impersonation");
        let repost = EventBuilder::new(Kind::Repost, &forged_json)
            .tags(vec![nostr::event::Tag::event(original.id)])
            .finalize(&test_keys())
            .unwrap();
        let err = extract_reposted_event(&repost)
            .expect_err("forged embedded event must be rejected");
        assert!(err.contains("signature verification"), "{err}");
    }
    #[test]
    fn test_extract_reposted_event_rejects_mismatched_e_tag() {
        let original_a = create_test_event(Kind::TextNote, "Note A");
        let original_b = create_test_event(Kind::TextNote, "Note B");
        let repost = EventBuilder::new(Kind::Repost, original_a.as_json())
            .tags(vec![nostr::event::Tag::event(original_b.id)])
            .finalize(&test_keys())
            .unwrap();
        let err = extract_reposted_event(&repost)
            .expect_err("embedded event disagreeing with e-tag must be rejected");
        assert!(err.contains("does not match"), "{err}");
    }
    #[test]
    fn test_extract_reposted_event_rejects_protected_event() {
        let keys = test_keys();
        let protected = EventBuilder::new(Kind::TextNote, "Protected note")
            .tag(nostr::event::Tag::protected())
            .finalize(&keys)
            .unwrap();
        let repost = EventBuilder::new(Kind::Repost, protected.as_json())
            .tags(vec![nostr::event::Tag::event(protected.id)])
            .finalize(&test_keys())
            .unwrap();
        let err = extract_reposted_event(&repost)
            .expect_err("NIP-70 protected event must not be unwrapped in repost");
        assert!(err.contains("Protected"), "{err}");
    }
    #[test]
    fn test_extract_reposted_event_accepts_verified_matching_e_tag() {
        let original = create_test_event(Kind::TextNote, "Verified note");
        let repost = EventBuilder::new(Kind::Repost, original.as_json())
            .tags(vec![nostr::event::Tag::event(original.id)])
            .finalize(&test_keys())
            .unwrap();
        let extracted = extract_reposted_event(&repost).unwrap();
        assert_eq!(extracted.id, original.id);
    }
    #[test]
    fn test_repost_original_ref_empty_content_with_e_tag() {
        use nostr_sdk::prelude::EventId;
        let original_id = EventId::from_slice(&[7u8; 32]).unwrap();
        let repost = EventBuilder::new(Kind::Repost, "")
            .tags(vec![nostr::event::Tag::event(original_id)])
            .finalize(&test_keys())
            .unwrap();
        assert_eq!(repost_original_ref(&repost), Some(original_id));
    }
    #[test]
    fn test_repost_original_ref_no_e_tag() {
        // Content unparseable AND no e tag: nothing to hydrate from.
        let repost = create_test_event(Kind::Repost, "");
        assert_eq!(repost_original_ref(&repost), None);
    }
    #[test]
    fn test_repost_original_ref_non_repost() {
        let note = create_test_event(Kind::TextNote, "plain note");
        assert_eq!(repost_original_ref(&note), None);
    }
    #[test]
    fn test_feed_item_original_post() {
        let event = create_test_event(Kind::TextNote, "Hello");
        let item = FeedItem::original(event.clone());
        assert_eq!(item.event().id, event.id);
        assert_eq!(item.sort_timestamp(), event.created_at);
        assert!(item.repost_info().is_none());
    }
    #[test]
    fn test_feed_item_repost() {
        let original = create_test_event(Kind::TextNote, "Original");
        let reposter = PublicKey::from_slice(&[2u8; 32]).unwrap();
        let repost_time = Timestamp::from(1234567890);
        let item = FeedItem::repost(original.clone(), reposter, repost_time);
        assert_eq!(item.event().id, original.id);
        assert_eq!(item.sort_timestamp(), repost_time);
        let (by, time) = item.repost_info().unwrap();
        assert_eq!(by, reposter);
        assert_eq!(time, repost_time);
    }
    #[test]
    fn test_process_events_handles_generic_repost() {
        let original = create_test_event(Kind::TextNote, "Original for generic repost");
        let original_json = original.as_json();
        let generic_repost = create_test_event(Kind::GenericRepost, &original_json);
        let events = vec![generic_repost];
        let items = process_events_to_feed_items(events);
        assert_eq!(items.len(), 1);
        assert!(items[0].repost_info().is_some());
        assert_eq!(items[0].event().content, "Original for generic repost");
    }
    #[test]
    fn test_process_events_sorts_by_timestamp_desc() {
        let note1 = create_test_event(Kind::TextNote, "First");
        let note2 = create_test_event(Kind::TextNote, "Second");
        let note3 = create_test_event(Kind::TextNote, "Third");
        let events = vec![note1, note2, note3];
        let items = process_events_to_feed_items(events);
        // Verify descending sort order
        for w in items.windows(2) {
            assert!(w[0].sort_timestamp() >= w[1].sort_timestamp());
        }
    }
    #[test]
    fn test_expand_events_for_prefetch() {
        let original = create_test_event(Kind::TextNote, "Original post");
        let original_json = original.as_json();
        let repost = create_test_event(Kind::Repost, &original_json);
        let note = create_test_event(Kind::TextNote, "Regular note");
        let events = vec![repost.clone(), note.clone()];
        let expanded = expand_events_for_prefetch(&events);
        assert_eq!(expanded.len(), 3);
    }
}
