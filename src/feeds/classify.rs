//! Unified feed classification: one pure predicate that converts raw Nostr
//! events into [`FeedItem`]s for every feed surface.
//!
//! Before this module, the repost-unwrap / reply-filter / comment-gate logic
//! was inlined (with subtle per-site drift) at ~11 call sites: the loaders in
//! `routes/home/feed_loaders.rs`, the streaming path, the NDB pre-step
//! (`utils::repost.rs::process_events_to_feed_items`), and the three
//! real-time callbacks in `routes/home/mod.rs`. Those sites now all delegate
//! here; each feed picks a [`FeedRules`] flavor and gets identical behavior
//! on initial load, pagination, streaming, and real-time.
//!
//! # Rule flavors (characterized from the pre-unification call sites)
//!
//! - [`RepliesMode::TopLevelOnly`] — the Following tab: kind-1 thread replies
//!   are dropped; kind-1111 comments only as topic posts (NIP-73 `I` hashtag
//!   tags), also reply-filtered.
//! - [`RepliesMode::All`] — the FollowingWithReplies tab: every kind-1 note
//!   and every kind-1111 comment from the feed's authors.
//! - [`RepliesMode::Broadcast`] — global / people-list / relay feeds: kind-1
//!   notes keep their replies; kind-1111 comments only as topic posts
//!   (reply status not considered).
//!
//! Reposts (kind 6 and kind 16, NIP-18) are unwrapped into
//! [`FeedItem::Repost`] under every rules flavor; a repost whose content does
//! not parse as the original event is logged and dropped — callers that can
//! await recover it via [`crate::feeds::repost_hydration`] (the original is
//! referenced by its required `e` tag).

use crate::feeds::definition::{FeedDefinition, HomeContentTypes};
use crate::feeds::types::FeedItem;
use nostr::event::{Event, Kind};
use nostr::key::PublicKey;
use std::collections::HashSet;

/// How a feed treats conversation events (kind-1 replies and kind-1111
/// comments). See the module docs for the flavor each feed uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepliesMode {
    /// Following flavor: top-level posts only.
    TopLevelOnly,
    /// FollowingWithReplies flavor: every note and every comment.
    All,
    /// Broadcast flavor (global, people lists, relay feeds).
    Broadcast,
}

/// Classification rules for one feed surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FeedRules {
    pub replies: RepliesMode,
}

impl FeedRules {
    /// The Following tab (and its favorite-relay / streaming fallbacks):
    /// top-level posts only.
    pub const FOLLOWING: FeedRules = FeedRules {
        replies: RepliesMode::TopLevelOnly,
    };
    /// The FollowingWithReplies tab: all notes and comments.
    pub const FOLLOWING_WITH_REPLIES: FeedRules = FeedRules {
        replies: RepliesMode::All,
    };
    /// Global, people-list and relay feeds.
    pub const BROADCAST: FeedRules = FeedRules {
        replies: RepliesMode::Broadcast,
    };
}

/// Classify a single event into a feed item under `rules`.
///
/// Returns `None` for events the feed does not render (off-kind events,
/// replies the rules drop, comments that are not topic posts where the rules
/// require it, and reposts whose embedded original fails to parse — NIP-18
/// permits empty content; async call sites recover those via
/// [`crate::feeds::repost_hydration`]).
/// Whether an unwrapped NIP-18 repost target is a renderable feed card kind
/// (preventing metadata/lists/zaps/edits/etc. from falling through into raw `NoteCard`).
fn is_renderable_repost_original(event: &Event) -> bool {
    match event.kind {
        Kind::TextNote
        | Kind::Comment
        | Kind::LongFormTextNote
        | Kind::Poll
        | Kind::VoiceMessage
        | Kind::VoiceMessageReply => true,
        Kind::Custom(20) => !crate::utils::stories::is_story_event(event),
        Kind::Custom(21) | Kind::Custom(34235) | Kind::Custom(9802) => true,
        Kind::Custom(22) | Kind::Custom(34236) => !crate::utils::stories::is_story_event(event),
        Kind::Custom(k) if k == crate::utils::nips::zap_poll::KIND_ZAP_POLL => true,
        _ => false,
    }
}

pub fn classify_event(event: &Event, rules: FeedRules) -> Option<FeedItem> {
    if crate::utils::repost::is_repost(event) {
        return match crate::utils::repost::extract_reposted_event(event) {
            Ok(original) => {
                if !is_renderable_repost_original(&original) {
                    return None;
                }
                Some(FeedItem::repost(original, event.pubkey, event.created_at))
            }
            Err(e) => {
                // Debug, not warn: empty-content reposts are spec-legal and
                // common; the hydration fallback owns recovery, and this
                // fires for every dropped repost on every pass (the cursor
                // only advances past kept items).
                log::debug!(
                    "Repost {} dropped by classifier (unparseable content, \
                     e-tag hydration fallback applies): {}",
                    event.id,
                    e
                );
                None
            }
        };
    }
    match event.kind {
        Kind::TextNote => {
            let keep = match rules.replies {
                RepliesMode::TopLevelOnly => !crate::utils::event::is_thread_reply(event),
                RepliesMode::All | RepliesMode::Broadcast => true,
            };
            keep.then(|| FeedItem::original(event.clone()))
        }
        Kind::Comment => match rules.replies {
            RepliesMode::All => Some(FeedItem::original(event.clone())),
            RepliesMode::TopLevelOnly => {
                if crate::stores::topic_store::is_topic_post(event)
                    && !crate::utils::event::is_thread_reply(event)
                {
                    Some(FeedItem::original(event.clone()))
                } else {
                    None
                }
            }
            RepliesMode::Broadcast => {
                if crate::stores::topic_store::is_topic_post(event) {
                    Some(FeedItem::original(event.clone()))
                } else {
                    None
                }
            }
        },
        _ => None,
    }
}

/// Classify a batch of events into feed items sorted newest-first.
///
/// Does not dedup (callers own merge/dedup — see `feeds::list::FeedList`);
/// sorting is by `sort_timestamp` descending (repost time for reposts,
/// `created_at` otherwise), matching every pre-unification call site.
pub fn classify_events(events: Vec<Event>, rules: FeedRules) -> Vec<FeedItem> {
    let mut items: Vec<FeedItem> = events
        .into_iter()
        .filter_map(|event| classify_event(&event, rules))
        .collect();
    crate::feeds::ordering::sort_feed_items(&mut items);
    items
}

/// Configurable classification rules driven by `HomeContentTypes` and/or a
/// user-authored [`FeedDefinition`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DynamicFeedRules {
    pub replies: RepliesMode,
    pub is_open_broadcast: bool,
    pub content_types: HomeContentTypes,
    pub required_hashtags: Vec<String>,
    pub excluded_authors: HashSet<PublicKey>,
    pub excluded_keywords: Vec<String>,
    pub wot_only: bool,
}

impl DynamicFeedRules {
    /// Construct rules for a standard Home surface with the user's configured
    /// `HomeContentTypes`.
    pub fn for_home(rules: FeedRules, content_types: HomeContentTypes) -> Self {
        Self {
            replies: rules.replies,
            is_open_broadcast: rules.replies == RepliesMode::Broadcast,
            content_types,
            required_hashtags: Vec::new(),
            excluded_authors: HashSet::new(),
            excluded_keywords: Vec::new(),
            wot_only: false,
        }
    }

    /// Construct rules from a user-authored [`FeedDefinition`].
    pub fn from_definition(def: &FeedDefinition) -> Self {
        Self::from_definition_and_hashtags(def, def.collected_hashtags())
    }

    /// Construct rules from a user-authored [`FeedDefinition`] using live-resolved
    /// hashtags (e.g. from NIP-51 `kind:10015`/`30015` Interest Lists/Sets).
    pub fn from_definition_and_hashtags(
        def: &FeedDefinition,
        resolved_hashtags: Vec<String>,
    ) -> Self {
        let excluded_authors = def
            .excluded_authors
            .iter()
            .filter_map(|raw| PublicKey::parse(raw.trim()).ok())
            .collect();
        let excluded_keywords = def
            .excluded_keywords
            .iter()
            .map(|k| k.trim().to_lowercase())
            .filter(|k| !k.is_empty())
            .collect();
        let replies = if def.include_replies {
            RepliesMode::All
        } else {
            RepliesMode::TopLevelOnly
        };
        let mut required_hashtags = Vec::new();
        for raw in resolved_hashtags {
            let norm = raw.trim().trim_start_matches('#').to_lowercase();
            if !norm.is_empty() && !required_hashtags.contains(&norm) {
                required_hashtags.push(norm);
            }
        }
        Self {
            replies,
            is_open_broadcast: def.is_open_broadcast(),
            content_types: def.content_types,
            required_hashtags,
            excluded_authors,
            excluded_keywords,
            wot_only: def.wot_only,
        }
    }
}

fn event_matches_excluded_keyword(event: &Event, keywords: &[String]) -> bool {
    if keywords.is_empty() {
        return false;
    }
    let content_lower = event.content.to_lowercase();
    if keywords.iter().any(|kw| content_lower.contains(kw)) {
        return true;
    }
    if let Some(title) = crate::utils::event::tag_value(event, "title") {
        let title_lower = title.to_lowercase();
        if keywords.iter().any(|kw| title_lower.contains(kw)) {
            return true;
        }
    }
    false
}

fn event_matches_any_hashtag(event: &Event, required: &[String]) -> bool {
    if required.is_empty() {
        return true;
    }
    event.tags.iter().any(|tag| {
        let slice = tag.as_slice();
        let Some(tag_name) = slice.first().map(|s| s.as_str()) else {
            return false;
        };
        let Some(val) = slice.get(1).map(|s| s.as_str()) else {
            return false;
        };
        if tag_name == "t" {
            let norm = val.trim().trim_start_matches('#').to_lowercase();
            return required.iter().any(|r| r == &norm);
        }
        if tag_name == "I" && val.starts_with('#') {
            let norm = val.trim_start_matches('#').to_lowercase();
            return required.iter().any(|r| r == &norm);
        }
        false
    })
}

fn classify_non_repost_kind(event: &Event, rules: &DynamicFeedRules) -> Option<FeedItem> {
    let ct = &rules.content_types;
    match event.kind {
        Kind::TextNote => {
            if !ct.notes {
                return None;
            }
            let keep = match rules.replies {
                RepliesMode::TopLevelOnly => !crate::utils::event::is_thread_reply(event),
                RepliesMode::All | RepliesMode::Broadcast => true,
            };
            keep.then(|| FeedItem::original(event.clone()))
        }
        Kind::Comment => {
            if !ct.topic_posts && rules.replies != RepliesMode::All {
                return None;
            }
            match rules.replies {
                RepliesMode::All => Some(FeedItem::original(event.clone())),
                RepliesMode::TopLevelOnly => {
                    if crate::stores::topic_store::is_topic_post(event)
                        && !crate::utils::event::is_thread_reply(event)
                    {
                        Some(FeedItem::original(event.clone()))
                    } else {
                        None
                    }
                }
                RepliesMode::Broadcast => {
                    if crate::stores::topic_store::is_topic_post(event) {
                        Some(FeedItem::original(event.clone()))
                    } else {
                        None
                    }
                }
            }
        }
        Kind::Custom(20) => {
            (ct.photos && !crate::utils::stories::is_story_event(event))
                .then(|| FeedItem::original(event.clone()))
        }
        Kind::Custom(21) | Kind::Custom(34235) => {
            ct.videos.then(|| FeedItem::original(event.clone()))
        }
        Kind::Custom(22) | Kind::Custom(34236) => {
            (ct.shorts && !crate::utils::stories::is_story_event(event))
                .then(|| FeedItem::original(event.clone()))
        }
        Kind::LongFormTextNote => ct.articles.then(|| FeedItem::original(event.clone())),
        Kind::Poll => ct.polls.then(|| FeedItem::original(event.clone())),
        Kind::Custom(k) if k == crate::utils::nips::zap_poll::KIND_ZAP_POLL => {
            ct.polls.then(|| FeedItem::original(event.clone()))
        }
        Kind::VoiceMessage | Kind::VoiceMessageReply => {
            ct.voice.then(|| FeedItem::original(event.clone()))
        }
        Kind::Custom(9802) => ct.highlights.then(|| FeedItem::original(event.clone())),
        _ => None,
    }
}

/// Classify an event under [`DynamicFeedRules`] (used by customizable Home
/// feeds and user-authored Custom Feeds).
pub fn classify_event_dynamic(event: &Event, rules: &DynamicFeedRules) -> Option<FeedItem> {
    if rules.excluded_authors.contains(&event.pubkey) {
        return None;
    }
    if rules.wot_only {
        let pk = event.pubkey.to_hex();
        let trusted = crate::stores::nostr_client::is_following_cached(&pk)
            || crate::stores::social::wot_store::is_known_or_trusted(&pk);
        if !trusted {
            return None;
        }
    }
    if crate::utils::repost::is_repost(event) {
        if !rules.content_types.reposts {
            return None;
        }
        return match crate::utils::repost::extract_reposted_event(event) {
            Ok(original) => {
                if rules.excluded_authors.contains(&original.pubkey)
                    || event_matches_excluded_keyword(&original, &rules.excluded_keywords)
                    || !event_matches_any_hashtag(&original, &rules.required_hashtags)
                {
                    return None;
                }
                // Enforce the exact same content-type & renderability gate as
                // `filter_hydrated_repost_item` so inline kind-16 generic reposts
                // cannot bypass disabled content toggles or leak non-carded kinds.
                if original.kind != Kind::TextNote
                    && classify_non_repost_kind(&original, rules).is_none()
                {
                    return None;
                }
                Some(FeedItem::repost(original, event.pubkey, event.created_at))
            }
            Err(e) => {
                log::debug!(
                    "Repost {} dropped by dynamic classifier (e-tag hydration fallback applies): {}",
                    event.id,
                    e
                );
                None
            }
        };
    }
    if event_matches_excluded_keyword(event, &rules.excluded_keywords) {
        return None;
    }
    if !event_matches_any_hashtag(event, &rules.required_hashtags) {
        return None;
    }
    classify_non_repost_kind(event, rules)
}

/// Apply [`DynamicFeedRules`] to a hydrated `(repost, original)` pair (from
/// NIP-18 empty-content relay hydration) so hydrated reposts enforce the exact
/// same author/WoT/keyword/hashtag/content-type gates as inline reposts.
pub fn filter_hydrated_repost_item(
    repost: &Event,
    original: &Event,
    rules: &DynamicFeedRules,
) -> Option<FeedItem> {
    if !rules.content_types.reposts {
        return None;
    }
    if rules.excluded_authors.contains(&repost.pubkey)
        || rules.excluded_authors.contains(&original.pubkey)
    {
        return None;
    }
    if rules.wot_only {
        let pk = repost.pubkey.to_hex();
        let trusted = crate::stores::nostr_client::is_following_cached(&pk)
            || crate::stores::social::wot_store::is_known_or_trusted(&pk);
        if !trusted {
            return None;
        }
    }
    if event_matches_excluded_keyword(original, &rules.excluded_keywords)
        || !event_matches_any_hashtag(original, &rules.required_hashtags)
    {
        return None;
    }
    // Check that the original event's kind is eligible under the feed's content types
    // (Kind 1 notes are always allowed for Kind 6 reposts when reposts are enabled).
    if original.kind != Kind::TextNote && classify_non_repost_kind(original, rules).is_none() {
        return None;
    }
    Some(FeedItem::repost(
        original.clone(),
        repost.pubkey,
        repost.created_at,
    ))
}

/// Classify a batch of events under [`DynamicFeedRules`] sorted newest-first
/// with deterministic ascending-id tiebreaking.
pub fn classify_events_dynamic(events: Vec<Event>, rules: &DynamicFeedRules) -> Vec<FeedItem> {
    let mut items: Vec<FeedItem> = events
        .into_iter()
        .filter_map(|event| classify_event_dynamic(&event, rules))
        .collect();
    crate::feeds::ordering::sort_feed_items(&mut items);
    items
}

/// Classify a batch of events under [`DynamicFeedRules`] while preserving input
/// ordering (used for ranked sources such as NIP-90 DVMs).
pub fn classify_events_dynamic_preserving_order(
    events: Vec<Event>,
    rules: &DynamicFeedRules,
) -> Vec<FeedItem> {
    events
        .into_iter()
        .filter_map(|event| classify_event_dynamic(&event, rules))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, EventId, FinalizeEvent, Tag};
    use nostr::nips::nip10::{Marker, Nip10Tag};
    use nostr::nips::nip22::Nip22Tag;
    use nostr::nips::nip73::ExternalContentId;
    use nostr_sdk::prelude::{Keys, Timestamp};

    fn keys() -> Keys {
        Keys::generate()
    }

    fn root_marker_tag() -> Tag {
        Tag::from(Nip10Tag::Event {
            id: EventId::from_slice(&[1u8; 32]).expect("valid id"),
            relay_hint: None,
            marker: Some(Marker::Root),
            public_key: None,
        })
    }

    fn note(kind: Kind, secs: u64, tags: Vec<Tag>) -> Event {
        EventBuilder::new(kind, "test")
            .tags(tags)
            .custom_created_at(Timestamp::from(secs))
            .finalize(&keys())
            .expect("signed test event")
    }

    fn topic_tag() -> Tag {
        Tag::from(Nip22Tag::ExternalContent {
            content: ExternalContentId::Hashtag("rust".to_string()),
            hint: None,
            uppercase: true,
        })
    }

    fn kind_name(kind: Kind) -> &'static str {
        match kind {
            Kind::TextNote => "note",
            Kind::Repost => "repost",
            Kind::GenericRepost => "generic repost",
            _ => "other",
        }
    }

    #[test]
    fn top_level_only_keeps_plain_notes() {
        let event = note(Kind::TextNote, 100, vec![]);
        assert!(classify_event(&event, FeedRules::FOLLOWING).is_some());
    }

    #[test]
    fn top_level_only_drops_thread_replies() {
        let reply = note(Kind::TextNote, 100, vec![root_marker_tag()]);
        assert!(classify_event(&reply, FeedRules::FOLLOWING).is_none());
    }

    #[test]
    fn top_level_only_keeps_topic_comment_roots_only() {
        let topic_root = note(Kind::Comment, 100, vec![topic_tag()]);
        assert!(classify_event(&topic_root, FeedRules::FOLLOWING).is_some());

        let plain_comment = note(Kind::Comment, 100, vec![]);
        assert!(classify_event(&plain_comment, FeedRules::FOLLOWING).is_none());

        // Topic post that is itself a reply: still dropped under Following.
        let topic_reply = note(Kind::Comment, 100, vec![topic_tag(), root_marker_tag()]);
        assert!(classify_event(&topic_reply, FeedRules::FOLLOWING).is_none());
    }

    #[test]
    fn all_keeps_replies_and_every_comment() {
        let reply = note(Kind::TextNote, 100, vec![root_marker_tag()]);
        assert!(classify_event(&reply, FeedRules::FOLLOWING_WITH_REPLIES).is_some());

        let plain_comment = note(Kind::Comment, 100, vec![]);
        assert!(
            classify_event(&plain_comment, FeedRules::FOLLOWING_WITH_REPLIES).is_some()
        );

        let topic_reply = note(Kind::Comment, 100, vec![topic_tag(), root_marker_tag()]);
        assert!(
            classify_event(&topic_reply, FeedRules::FOLLOWING_WITH_REPLIES).is_some()
        );
    }

    #[test]
    fn broadcast_keeps_note_replies_and_topic_comments() {
        // Characterizes `load_global_feed` / `load_people_list_feed` /
        // `load_relay_feed`: replies stay (a global firehose has no thread
        // context to drop them from), comments still need a topic tag.
        let reply = note(Kind::TextNote, 100, vec![root_marker_tag()]);
        assert!(classify_event(&reply, FeedRules::BROADCAST).is_some());

        let topic_reply = note(Kind::Comment, 100, vec![topic_tag(), root_marker_tag()]);
        assert!(classify_event(&topic_reply, FeedRules::BROADCAST).is_some());

        let plain_comment = note(Kind::Comment, 100, vec![]);
        assert!(classify_event(&plain_comment, FeedRules::BROADCAST).is_none());
    }

    #[test]
    fn reposts_of_both_kinds_are_unwrapped() {
        let original = note(Kind::TextNote, 50, vec![]);
        for kind in [Kind::Repost, Kind::GenericRepost] {
            let repost = EventBuilder::new(kind, original.as_json())
                .custom_created_at(Timestamp::from(100))
                .finalize(&keys())
                .expect("signed repost");
            let item =
                classify_event(&repost, FeedRules::FOLLOWING).unwrap_or_else(|| {
                    panic!("{} should classify", kind_name(kind))
                });
            match item {
                FeedItem::Repost {
                    original: inner,
                    repost_timestamp,
                    ..
                } => {
                    assert_eq!(inner.id, original.id);
                    assert_eq!(repost_timestamp.as_secs(), 100);
                }
                other => panic!("{} should be a Repost, got {other:?}", kind_name(kind)),
            }
        }
    }

    #[test]
    fn malformed_repost_is_dropped() {
        let repost = EventBuilder::new(Kind::Repost, "not json")
            .finalize(&keys())
            .expect("signed malformed repost");
        assert!(classify_event(&repost, FeedRules::FOLLOWING).is_none());
    }

    #[test]
    fn off_feed_kinds_are_dropped() {
        for kind in [Kind::Metadata, Kind::Reaction, Kind::LongFormTextNote] {
            let event = note(kind, 100, vec![]);
            assert!(classify_event(&event, FeedRules::BROADCAST).is_none());
        }
    }

    #[test]
    fn classify_events_sorts_newest_first_by_repost_time() {
        let original = note(Kind::TextNote, 50, vec![]);
        let old_note = note(Kind::TextNote, 100, vec![]);
        let new_repost = EventBuilder::new(Kind::Repost, original.as_json())
            .custom_created_at(Timestamp::from(300))
            .finalize(&keys())
            .expect("signed repost");
        let mid_note = note(Kind::TextNote, 200, vec![]);

        let items = classify_events(
            vec![old_note, new_repost, mid_note],
            FeedRules::FOLLOWING,
        );
        let stamps: Vec<u64> = items.iter().map(|i| i.sort_timestamp().as_secs()).collect();
        assert_eq!(stamps, vec![300, 200, 100]);
        // The repost sorts by repost time, not the original's created_at.
        assert!(items[0].repost_info().is_some());
    }

    #[test]
    fn dynamic_rules_respect_content_type_toggles_and_story_exclusion() {
        let article = note(Kind::LongFormTextNote, 200, vec![]);
        let photo = note(Kind::Custom(20), 210, vec![]);
        let story_photo = note(
            Kind::Custom(20),
            215,
            vec![Tag::custom("L", [nostrblue_protocol::stories::STORY_LABEL])],
        );
        let poll = note(Kind::Poll, 220, vec![]);

        // Default rules drop non-note kinds.
        let default_rules = DynamicFeedRules::for_home(FeedRules::FOLLOWING, HomeContentTypes::default());
        assert!(classify_event_dynamic(&article, &default_rules).is_none());
        assert!(classify_event_dynamic(&photo, &default_rules).is_none());
        assert!(classify_event_dynamic(&poll, &default_rules).is_none());

        // Enabling photos + articles + polls keeps them (while still excluding stories).
        let rich = HomeContentTypes {
            photos: true,
            articles: true,
            polls: true,
            ..HomeContentTypes::default()
        };
        let rich_rules = DynamicFeedRules::for_home(FeedRules::FOLLOWING, rich);
        assert!(classify_event_dynamic(&article, &rich_rules).is_some());
        assert!(classify_event_dynamic(&photo, &rich_rules).is_some());
        assert!(classify_event_dynamic(&story_photo, &rich_rules).is_none());
        assert!(classify_event_dynamic(&poll, &rich_rules).is_some());
    }

    #[test]
    fn dynamic_rules_filter_hashtags_keywords_and_excluded_authors() {
        let blocked_keys = Keys::generate();
        let allowed_keys = Keys::generate();
        let blocked_ev = EventBuilder::new(Kind::TextNote, "rust is awesome")
            .tag(Tag::hashtag("rust"))
            .finalize(&blocked_keys)
            .unwrap();
        let spam_ev = EventBuilder::new(Kind::TextNote, "buy crypto now #rust")
            .tag(Tag::hashtag("rust"))
            .finalize(&allowed_keys)
            .unwrap();
        let good_ev = EventBuilder::new(Kind::TextNote, "building nostr in rust")
            .tag(Tag::hashtag("Rust"))
            .finalize(&allowed_keys)
            .unwrap();
        let wrong_tag = EventBuilder::new(Kind::TextNote, "hello world")
            .tag(Tag::hashtag("cooking"))
            .finalize(&allowed_keys)
            .unwrap();

        let def = FeedDefinition {
            id: "test".to_string(),
            name: "Rust".to_string(),
            sources: vec![crate::feeds::definition::FeedSource::Hashtags {
                tags: vec!["rust".to_string()],
            }],
            excluded_authors: vec![blocked_keys.public_key().to_hex()],
            excluded_keywords: vec!["crypto".to_string()],
            ..FeedDefinition::default()
        };
        let rules = DynamicFeedRules::from_definition(&def);
        assert!(classify_event_dynamic(&blocked_ev, &rules).is_none());
        assert!(classify_event_dynamic(&spam_ev, &rules).is_none());
        assert!(classify_event_dynamic(&wrong_tag, &rules).is_none());
        assert!(classify_event_dynamic(&good_ev, &rules).is_some());
    }

    #[test]
    fn dynamic_rules_with_live_resolved_interest_set_hashtags_retain_newly_added_tags() {
        let author = Keys::generate();
        let new_tag_ev = EventBuilder::new(Kind::TextNote, "live interest set update #nostr")
            .tag(Tag::hashtag("nostr"))
            .finalize(&author)
            .unwrap();
        let unrelated_ev = EventBuilder::new(Kind::TextNote, "unrelated #cooking")
            .tag(Tag::hashtag("cooking"))
            .finalize(&author)
            .unwrap();

        let def = FeedDefinition {
            id: "interest-feed".to_string(),
            name: "Tech".to_string(),
            sources: vec![crate::feeds::definition::FeedSource::InterestSet {
                identifier: "tech".to_string(),
                name: "Tech".to_string(),
                hashtags: vec!["rust".to_string()],
            }],
            ..FeedDefinition::default()
        };

        // Stale snapshot alone only knows about "rust" and drops "#nostr".
        let stale_rules = DynamicFeedRules::from_definition(&def);
        assert!(classify_event_dynamic(&new_tag_ev, &stale_rules).is_none());

        // Live-resolved hashtags include the newly added "nostr" tag and retain the post.
        let live_rules = DynamicFeedRules::from_definition_and_hashtags(
            &def,
            vec!["rust".to_string(), "#Nostr".to_string()],
        );
        let kept = classify_events_dynamic(
            vec![new_tag_ev.clone(), unrelated_ev],
            &live_rules,
        );
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].event().id, new_tag_ev.id);
    }

    #[test]
    fn dynamic_rules_propagate_open_broadcast_flag_for_custom_feeds() {
        let open_def = FeedDefinition {
            id: "open".to_string(),
            name: "Open".to_string(),
            sources: vec![crate::feeds::definition::FeedSource::Global],
            ..FeedDefinition::default()
        };
        let open_rules = DynamicFeedRules::from_definition(&open_def);
        assert!(open_rules.is_open_broadcast);

        let following_def = FeedDefinition {
            id: "following".to_string(),
            name: "Following".to_string(),
            sources: vec![crate::feeds::definition::FeedSource::Following],
            ..FeedDefinition::default()
        };
        let following_rules = DynamicFeedRules::from_definition(&following_def);
        assert!(!following_rules.is_open_broadcast);

        let home_broadcast =
            DynamicFeedRules::for_home(FeedRules::BROADCAST, HomeContentTypes::default());
        assert!(home_broadcast.is_open_broadcast);
    }
}
