//! Event helpers shared across the codebase: thread markers, tag reads,
//! NIP-19 addresses and NIP-92 `imeta` fields.
//!
//! A tag's *value* here is its second element — what a tag carries for the
//! name it is filed under. Reads go through [`Tag::kind`] and
//! [`Tag::content`]: a tag the SDK parsed always has a name.

use nostr::event::{Event, Kind, Tag, Tags};
use nostr::key::PublicKey;
use nostr::nips::nip01::Coordinate;
use nostr::nips::nip10::Nip10Tag;
use nostr::nips::nip19::{Nip19Coordinate, ToBech32};

/// Check if an event is a voice message (Kind::VoiceMessage or Kind::VoiceMessageReply)
pub fn is_voice_message(event: &nostr::event::Event) -> bool {
    event.kind == Kind::VoiceMessage || event.kind == Kind::VoiceMessageReply
}

/// Check if a tag is an `e` tag with a NIP-10 `root` marker
/// (replacement for the removed 0.44 `Tag::is_root()` helper).
pub fn tag_is_root(tag: &Tag) -> bool {
    Nip10Tag::try_from(tag).map(|t| t.is_root()).unwrap_or(false)
}

/// Check if a tag is an `e` tag with a NIP-10 `reply` marker
/// (replacement for the removed 0.44 `Tag::is_reply()` helper).
pub fn tag_is_reply(tag: &Tag) -> bool {
    Nip10Tag::try_from(tag).map(|t| t.is_reply()).unwrap_or(false)
}

/// Check NIP-40 expiration on a tag collection using inclusive `exp <= now_secs`
/// comparison (working around `nostr` 0.45's strict `<` comparison).
pub fn tags_expired_at(tags: &Tags, now_secs: u64) -> bool {
    tags.iter().any(|tag| {
        tag.kind() == "expiration"
            && tag
                .content()
                .and_then(|s| s.parse::<u64>().ok())
                .is_some_and(|exp| exp <= now_secs)
    })
}

/// Check NIP-40 expiration using inclusive `exp <= now_secs` comparison
/// (working around `nostr` 0.45's strict `<` comparison).
pub fn is_event_expired_at(event: &Event, now_secs: u64) -> bool {
    tags_expired_at(&event.tags, now_secs)
}

/// Compute a strictly monotonic `created_at` timestamp (`max(now_secs, prev_secs.saturating_add(1))`)
/// so replaceable/addressable updates and NIP-88 vote changes published within
/// the same wall-clock second always supersede the previous event.
pub fn next_monotonic_created_at(prev_secs: u64, now_secs: u64) -> nostr::types::Timestamp {
    nostr::types::Timestamp::from(now_secs.max(prev_secs.saturating_add(1)))
}

/// Check if an event is a thread reply:
/// - Any event carrying explicit NIP-10 `root` or `reply` markers on an `e` tag.
/// - Any kind-1 text note with a legacy positional (unmarked, non-mention,
///   non-fork, non-quoted) `e` tag.
/// - Any kind-1111 NIP-22 comment with a lowercase (non-mention, non-fork) `e`
///   parent tag whose ID differs from any uppercase `E` root tag on the same
///   event (top-level comments on an event have `E == e`; top-level topic posts
///   use `I`/`i` hashtag tags and have no `e` tag).
///
/// Pure mention (`"mention"`), `"fork"`, and `q`-quoted `e` tags are never
/// treated as replies.
pub fn is_thread_reply(event: &Event) -> bool {
    let mut quoted_ids: std::collections::HashSet<nostr::event::EventId> =
        std::collections::HashSet::new();
    let mut upper_e_ids: std::collections::HashSet<nostr::event::EventId> =
        std::collections::HashSet::new();

    for tag in event.tags.iter() {
        match tag.kind() {
            "q" => {
                if let Some(id) = tag
                    .as_slice()
                    .get(1)
                    .and_then(|s| nostr::event::EventId::from_hex(s).ok())
                {
                    quoted_ids.insert(id);
                }
            }
            "E" if event.kind == Kind::Comment => {
                if let Some(id) = tag
                    .as_slice()
                    .get(1)
                    .and_then(|s| nostr::event::EventId::from_hex(s).ok())
                {
                    upper_e_ids.insert(id);
                }
            }
            _ => {}
        }
    }

    let has_valid_reply_e = |tag: &Tag| -> bool {
        if tag.kind() != "e" {
            return false;
        }
        let slice = tag.as_slice();
        if matches!(slice.get(3).map(String::as_str), Some("mention" | "fork")) {
            return false;
        }
        let Some(id) = slice
            .get(1)
            .and_then(|id| nostr::event::EventId::from_hex(id).ok())
        else {
            return false;
        };
        // Unmarked `e` tag duplicating a `q` quote citation is not a thread reply.
        if slice.get(3).is_none_or(|m| m.is_empty()) && quoted_ids.contains(&id) {
            return false;
        }
        // Top-level NIP-22 comment on an event carries `E == e` for the root item.
        if event.kind == Kind::Comment && upper_e_ids.contains(&id) {
            return false;
        }
        true
    };

    for tag in event.tags.iter() {
        if tag_is_root(tag) || tag_is_reply(tag) {
            return true;
        }
        if matches!(event.kind, Kind::TextNote | Kind::Comment) && has_valid_reply_e(tag) {
            return true;
        }
    }
    false
}

/// The first `name` tag of a tag list.
pub fn first_tag<'a>(tags: &'a [Tag], name: &str) -> Option<&'a Tag> {
    tags.iter().find(|tag| tag.kind() == name)
}

/// The value of an event's first `name` tag.
pub fn tag_value(event: &Event, name: &str) -> Option<String> {
    first_tag_value(&event.tags, name)
}

/// The values of every `name` tag of an event, in tag order: the `image`
/// URLs of a profile, the `a` references of a calendar date.
pub fn tag_values(event: &Event, name: &str) -> Vec<String> {
    all_tag_values(&event.tags, name)
}

/// Everything after the name in the event's first `name` tag: a tag that
/// carries a list, like `["relays", url, ..]` or `["price", "21", "USD"]`.
pub fn tag_list(event: &Event, name: &str) -> Vec<String> {
    first_tag(&event.tags, name)
        .map(|tag| tag.as_slice()[1..].to_vec())
        .unwrap_or_default()
}

/// Everything after the name in every `name` tag of an event, in tag order:
/// repeated multi-element tags like `["poll_option", "<index>", "<label>"]`.
pub fn tag_lists(event: &Event, name: &str) -> Vec<Vec<String>> {
    event
        .tags
        .iter()
        .filter(|tag| tag.kind() == name)
        .map(|tag| tag.as_slice()[1..].to_vec())
        .collect()
}

/// [`tag_value`] over a tag list.
pub fn first_tag_value(tags: &[Tag], name: &str) -> Option<String> {
    first_tag(tags, name).and_then(|tag| tag.content().map(str::to_string))
}

/// [`tag_values`] over a tag list.
pub fn all_tag_values(tags: &[Tag], name: &str) -> Vec<String> {
    tags.iter()
        .filter(|tag| tag.kind() == name)
        .filter_map(|tag| tag.content().map(str::to_string))
        .collect()
}

/// A bech32 `naddr` for an addressable event — its `kind:pubkey:d-tag`
/// coordinate — with no relay hints. `None` when `pubkey` is not a hex key.
pub fn build_naddr(kind: u16, pubkey: &str, d_tag: &str) -> Option<String> {
    let public_key = PublicKey::from_hex(pubkey).ok()?;
    let coordinate = Coordinate::new(Kind::Custom(kind), public_key).identifier(d_tag);
    Nip19Coordinate::new(coordinate, Vec::new()).to_bech32().ok()
}

/// Every NIP-92 `imeta` tag of an event.
pub fn imeta_tags(event: &Event) -> impl Iterator<Item = &Tag> {
    event.tags.iter().filter(|tag| tag.kind() == "imeta")
}

/// The `key value` fields of one `imeta` tag. An element with no space in
/// it is not a field.
pub fn imeta_fields(tag: &Tag) -> impl Iterator<Item = (&str, &str)> + '_ {
    tag.as_slice()
        .iter()
        .skip(1)
        .filter_map(|field| field.split_once(' '))
}

/// The `duration` field of an event's first `imeta` tag, in seconds. A
/// `duration=<n>` element is read as well as the standard `duration <n>`.
pub fn imeta_duration(event: &Event) -> Option<f64> {
    let tag = first_tag(&event.tags, "imeta")?;
    tag.as_slice().iter().skip(1).find_map(|field| {
        let value = field
            .strip_prefix("duration ")
            .or_else(|| field.strip_prefix("duration="))?;
        value.parse().ok()
    })
}

/// An `imeta` `dim` field: `WxH`.
pub fn parse_dimensions(dim: &str) -> Option<(u64, u64)> {
    let (width, height) = dim.split_once('x')?;
    Some((width.trim().parse().ok()?, height.trim().parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::nips::nip19::FromBech32;
    use nostr::prelude::Keys;

    fn event_with(tags: Vec<Tag>) -> Event {
        EventBuilder::new(Kind::TextNote, "test")
            .tags(tags)
            .finalize(&Keys::generate())
            .expect("signed test event")
    }

    /// The first tag of a name wins for a single value; every tag of the
    /// name counts for the list; a list tag yields all of its elements
    /// after the name.
    #[test]
    fn tag_reads_pick_the_first_tag_or_every_one() {
        let event = event_with(vec![
            Tag::custom("title", ["first"]),
            Tag::custom("title", ["second"]),
            Tag::custom("image", ["https://a/1.png", "1920x1080"]),
            Tag::custom("image", ["https://a/2.png"]),
            Tag::custom("price", ["21", "USD"]),
            Tag::custom("empty", std::iter::empty::<String>()),
        ]);
        assert_eq!(tag_value(&event, "title").as_deref(), Some("first"));
        assert_eq!(tag_value(&event, "missing"), None);
        assert_eq!(tag_value(&event, "empty"), None);
        assert_eq!(
            tag_values(&event, "image"),
            vec!["https://a/1.png", "https://a/2.png"]
        );
        assert_eq!(tag_values(&event, "missing"), Vec::<String>::new());
        assert_eq!(tag_list(&event, "price"), vec!["21", "USD"]);
        assert_eq!(tag_list(&event, "empty"), Vec::<String>::new());
        assert_eq!(
            first_tag_value(&event.tags, "title").as_deref(),
            Some("first")
        );
        assert_eq!(all_tag_values(&event.tags, "title").len(), 2);
    }

    /// The address decodes back to the coordinate it was built from, and
    /// a key that is not hex builds nothing.
    #[test]
    fn naddr_round_trips_its_coordinate() {
        let pubkey = Keys::generate().public_key().to_hex();
        let naddr = build_naddr(30023, &pubkey, "my-article").expect("an naddr");
        assert!(naddr.starts_with("naddr1"), "{naddr}");
        let decoded = Nip19Coordinate::from_bech32(&naddr).expect("decodes");
        assert_eq!(decoded.coordinate.kind.as_u16(), 30023);
        assert_eq!(decoded.coordinate.public_key.to_hex(), pubkey);
        assert_eq!(decoded.coordinate.identifier, "my-article");
        assert!(decoded.relays.is_empty());
        assert_eq!(build_naddr(30023, "npub-not-hex", "d"), None);
    }

    /// Fields split on the first space, bare elements are skipped, and a
    /// dimension is `WxH` with either side a number.
    #[test]
    fn imeta_fields_and_dimensions_parse() {
        let event = event_with(vec![
            Tag::custom("imeta", ["url https://a/x.png", "dim 480x360", "bare"]),
            Tag::custom("subject", ["not imeta"]),
        ]);
        let fields: Vec<(&str, &str)> = imeta_tags(&event)
            .flat_map(imeta_fields)
            .collect();
        assert_eq!(
            fields,
            vec![("url", "https://a/x.png"), ("dim", "480x360")]
        );
        assert_eq!(parse_dimensions("480x360"), Some((480, 360)));
        assert_eq!(parse_dimensions(" 12 x 34 "), Some((12, 34)));
        assert_eq!(parse_dimensions("480"), None);
        assert_eq!(parse_dimensions("480x360x2"), None);
        assert_eq!(parse_dimensions("widexhigh"), None);
    }

    /// The duration comes from the first `imeta` tag, in either field form.
    #[test]
    fn imeta_duration_reads_the_first_tag() {
        let event = event_with(vec![
            Tag::custom("imeta", ["url https://a/v.mp4", "duration 12.5"]),
            Tag::custom("imeta", ["duration 99"]),
        ]);
        assert_eq!(imeta_duration(&event), Some(12.5));
        let event = event_with(vec![Tag::custom("imeta", ["duration=7"])]);
        assert_eq!(imeta_duration(&event), Some(7.0));
        let event = event_with(vec![Tag::custom("imeta", ["url https://a/v.mp4"])]);
        assert_eq!(imeta_duration(&event), None);
    }

    #[test]
    fn is_thread_reply_handles_positional_mentions_and_nip22() {
        let keys = Keys::generate();
        let target_hex = nostr::event::EventId::from_byte_array([0x11; 32]).to_hex();

        // Legacy positional kind-1 reply (unmarked `e` tag)
        let legacy_reply = EventBuilder::new(Kind::TextNote, "legacy")
            .tag(Tag::parse(["e", &target_hex]).unwrap())
            .finalize(&keys)
            .unwrap();
        assert!(is_thread_reply(&legacy_reply));

        // Pure mention `e` tag is NOT a thread reply
        let pure_mention = EventBuilder::new(Kind::TextNote, "mention")
            .tag(Tag::parse(["e", &target_hex, "", "mention"]).unwrap())
            .finalize(&keys)
            .unwrap();
        assert!(!is_thread_reply(&pure_mention));

        // NIP-22 top-level topic post (only `I`/`i` hashtag tags) is NOT a reply
        let topic_root = EventBuilder::new(Kind::Comment, "topic root")
            .tags(vec![
                Tag::parse(["I", "#rust"]).unwrap(),
                Tag::parse(["K", "#"]).unwrap(),
                Tag::parse(["i", "#rust"]).unwrap(),
                Tag::parse(["k", "#"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();
        assert!(!is_thread_reply(&topic_root));

        // NIP-22 reply to a topic post carries lowercase `e` parent tag
        let topic_reply = EventBuilder::new(Kind::Comment, "topic reply")
            .tags(vec![
                Tag::parse(["I", "#rust"]).unwrap(),
                Tag::parse(["K", "#"]).unwrap(),
                Tag::parse(["e", &target_hex, "", &keys.public_key().to_hex()]).unwrap(),
                Tag::parse(["k", "1111"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();
        assert!(is_thread_reply(&topic_reply));

        // NIP-22 top-level comment on an event (`E == e`) is NOT a reply
        let top_comment = EventBuilder::new(Kind::Comment, "top comment")
            .tags(vec![
                Tag::parse(["E", &target_hex, "", &keys.public_key().to_hex()]).unwrap(),
                Tag::parse(["K", "20"]).unwrap(),
                Tag::parse(["e", &target_hex, "", &keys.public_key().to_hex()]).unwrap(),
                Tag::parse(["k", "20"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();
        assert!(!is_thread_reply(&top_comment));

        // `"fork"` marker and `q`-quoted unmarked `e` tags are NOT thread replies
        let fork_note = EventBuilder::new(Kind::TextNote, "fork")
            .tag(Tag::parse(["e", &target_hex, "", "fork"]).unwrap())
            .finalize(&keys)
            .unwrap();
        assert!(!is_thread_reply(&fork_note));

        let quote_note = EventBuilder::new(Kind::TextNote, "quote")
            .tags(vec![
                Tag::parse(["q", &target_hex]).unwrap(),
                Tag::parse(["e", &target_hex]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();
        assert!(!is_thread_reply(&quote_note));

        // Inclusive NIP-40 expiration (`exp <= now`)
        let exp_note = EventBuilder::new(Kind::TextNote, "expiring")
            .tag(Tag::parse(["expiration", "1000"]).unwrap())
            .finalize(&keys)
            .unwrap();
        assert!(!is_event_expired_at(&exp_note, 999));
        assert!(is_event_expired_at(&exp_note, 1000));
        assert!(is_event_expired_at(&exp_note, 1001));
        assert!(!tags_expired_at(&exp_note.tags, 999));
        assert!(tags_expired_at(&exp_note.tags, 1000));
        assert!(tags_expired_at(&exp_note.tags, 1001));

        // Non-numeric or absent expiration tags never expire
        let invalid_exp = Tags::from_list(vec![Tag::parse(["expiration", "not-a-number"]).unwrap()]);
        assert!(!tags_expired_at(&invalid_exp, u64::MAX));
        assert!(!tags_expired_at(&Tags::new(), u64::MAX));
    }
}
