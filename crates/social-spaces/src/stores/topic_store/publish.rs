//! A topic's pins and a user's subscriptions are each one event. Every
//! change to either is a delta on the event's newest verified version
//! (`replaceable_publish::publish_verified_replaceable`), never a rebuild
//! from the list in memory — so a pin set on another device, or a tag this
//! client does not write, survives an edit made here.

use super::*;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::replaceable_publish::{publish_verified_replaceable, ListMutation, Published};
use nostr::nips::nip22::CommentTarget;
use nostr::nips::nip25::ReactionTarget;
use nostr::nips::nip73::ExternalContentId;
use std::borrow::Cow;

pub async fn create_topic_metadata(
    topic: &str,
    description: &str,
    rules: &str,
) -> std::result::Result<String, String> {
    let d_tag = topic_metadata_d_tag(topic);
    let content = serde_json::json!({
        "description": description,
        "rules": rules,
    })
    .to_string();

    let builder = EventBuilder::new(Kind::ApplicationSpecificData, content)
        .tag(Tag::identifier(&d_tag));

    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Topic,
    )
    .await
    .map_err(|e| format!("Failed to sign topic metadata: {}", e))?;

    let event_id = event.id.to_hex();

    if dioxus::core::Runtime::try_current().is_some() {
        TOPIC_METADATA_CACHE.resolve().insert_entry(
            topic.to_string(),
            TopicMetadata {
                name: topic.to_string(),
                description: description.to_string(),
                rules: rules.to_string(),
                created_at: event.created_at.as_secs(),
                creator_pubkey: event.pubkey.to_hex(),
            },
        );
    }

    log::info!("Topic metadata published for #{}: {}", topic, event_id);
    Ok(event_id)
}

/// A topic's pins as its list event holds them: the `e` tags, in order.
fn pins_from_tags<'a>(tags: impl IntoIterator<Item = &'a Tag>) -> Vec<String> {
    tags.into_iter()
        .filter(|tag| tag.kind() == "e")
        .filter_map(|tag| tag.content())
        .map(str::to_string)
        .collect()
}

/// The change to a topic's pins that pins `event_id`.
fn add_topic_pin(event_id: &str) -> std::result::Result<ListMutation, String> {
    let id = EventId::from_hex(event_id)
        .map_err(|e| format!("Invalid event ID '{event_id}': {e}"))?;
    Ok(ListMutation::add(Tag::event(id)))
}

/// The change that unpins it: the entries naming `event_id`, and nothing
/// else.
fn remove_topic_pin(event_id: &str) -> ListMutation {
    let event_id = event_id.to_string();
    ListMutation::remove_where(move |tag| {
        tag.kind() == "e" && tag.content() == Some(event_id.as_str())
    })
}

/// Publish one change to a topic's pins on the newest verified version of
/// the list.
async fn publish_topic_pins(
    topic: &str,
    mutation: ListMutation,
) -> std::result::Result<Published, String> {
    publish_verified_replaceable(
        Kind::ApplicationSpecificData,
        Some(topic_pins_d_tag(topic)),
        mutation,
        QueueEventType::Topic,
    )
    .await
    .map_err(|e| e.to_string())
}

/// Pin a post in a topic. The change is a delta on the list's newest
/// verified version, so its other pins — and anything else the list carries
/// — stay. Returns the id of the event that reaches the relays; nothing is
/// published when the base could not be verified.
///
/// `current_pins` is what the caller shows; it bounds the list before the
/// publish, and the cache is then read off what was published.
pub async fn pin_post(
    topic: &str,
    event_id: &str,
    current_pins: &[String],
) -> std::result::Result<String, String> {
    if current_pins.len() >= MAX_PINS {
        return Err(format!("Maximum {} pinned posts reached", MAX_PINS));
    }
    if current_pins.contains(&event_id.to_string()) {
        return Err("Post already pinned".to_string());
    }
    let published = publish_topic_pins(topic, add_topic_pin(event_id)?).await?;
    TOPIC_PINS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(topic.to_string(), pins_from_tags(published.tags.iter()));
    log::info!("Pinned post {} in topic #{}", event_id, topic);
    Ok(published.event_id.to_hex())
}

/// Unpin a post in a topic, as a delta on the list's newest verified
/// version. Returns the id of the event that reaches the relays.
pub async fn unpin_post(topic: &str, event_id: &str) -> std::result::Result<String, String> {
    let published = publish_topic_pins(topic, remove_topic_pin(event_id)).await?;
    TOPIC_PINS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(topic.to_string(), pins_from_tags(published.tags.iter()));
    log::info!("Unpinned post {} in topic #{}", event_id, topic);
    Ok(published.event_id.to_hex())
}

pub async fn create_topic_post_with_media(
    topic: &str,
    content: &str,
    media_urls: Vec<String>,
) -> std::result::Result<String, String> {
    create_topic_post_with_options(topic, content, media_urls, TopicPublishOptions::default()).await
}

/// Publish a new topic thread root with optional Anonymous Mode (volatile RAM keys),
/// NIP-13 PoW, optional Subject title, and NIP-7D (`kind 11`) or NIP-22 (`kind 1111`) wire format.
pub async fn create_topic_post_with_options(
    topic: &str,
    content: &str,
    media_urls: Vec<String>,
    options: TopicPublishOptions,
) -> std::result::Result<String, String> {
    let clean_topic = topic.trim().trim_start_matches('#').to_ascii_lowercase();
    let mut builder = if options.use_nip7d_thread {
        let mut b = EventBuilder::new(
            Kind::Custom(nostrblue_protocol::topics::KIND_NIP7D_THREAD),
            content,
        )
        .tag(Tag::hashtag(&clean_topic));
        if let Some(ref subj) = options.subject
            && !subj.trim().is_empty()
        {
            b = b.tag(Tag::custom("title", vec![subj.trim().to_string()]));
        }
        b
    } else {
        let content_id = ExternalContentId::Hashtag(clean_topic.clone());
        let target = CommentTarget::external(Cow::Owned(content_id.clone()), None);
        let root = CommentTarget::external(Cow::Owned(content_id), None);
        let mut b = CommentBuilder::new(content, target)
            .root(root)
            .into_event_builder();
        if let Some(ref subj) = options.subject
            && !subj.trim().is_empty()
        {
            b = b.tag(Tag::custom("subject", vec![subj.trim().to_string()]));
        }
        b
    };

    for url in &media_urls {
        if let Some(fields) = crate::stores::media::imeta::peek_imeta_fields_for(url) {
            builder = builder.tag(Tag::custom("imeta", fields));
            continue;
        }
        let mut imeta_fields = vec![format!("url {}", url)];
        if let Some(mime) = crate::stores::nostr_client::detect_mime_type(url) {
            imeta_fields.push(format!("m {}", mime));
        }
        if imeta_fields.len() >= 2 {
            builder = builder.tag(Tag::custom("imeta", imeta_fields));
        }
    }

    let event = if options.anon_mode != AnonMode::Off {
        let keys = resolve_anon_keys(options.anon_mode, &format!("board:{clean_topic}"));
        let now = crate::platform::timestamp::now_secs();
        let ev = nostrblue_protocol::topics::sign_ephemeral_with_pow(
            builder,
            &keys,
            now,
            options.pow_bits,
        )?;
        crate::stores::publish_queue::enqueue_and_await(
            ev.clone(),
            crate::stores::publish_queue::types::QueueEventType::Topic,
            None,
            std::collections::HashMap::new(),
        )
        .await?;
        ev
    } else {
        crate::stores::publish_queue::enqueue_builder(
            builder,
            crate::stores::publish_queue::types::QueueEventType::Topic,
        )
        .await
        .map_err(|e| format!("Failed to sign topic post: {}", e))?
    };

    let event_id = event.id.to_hex();
    if let Some(parsed) = parse_topic_post(&event) {
        cache_topic_post(parsed);
    }
    log::info!("Topic post published in #{}: {}", clean_topic, event_id);
    Ok(event_id)
}

pub async fn create_topic_post(topic: &str, content: &str) -> std::result::Result<String, String> {
    create_topic_post_with_media(topic, content, Vec::new()).await
}

/// Build a NIP-22 compliant reply `EventBuilder` for either a NIP-7D `kind:11`
/// thread (populating `E`/`K`/`P` + `e`/`k`/`p` with relay and pubkey hints via
/// `CommentBuilder`, resolving root author from `P` then `E[3]`) or a NIP-73
/// `#topic` `kind:1111` comment thread.
pub(crate) fn build_topic_reply_builder(
    parent: &TopicPost,
    content: &str,
) -> std::result::Result<(EventBuilder, String), String> {
    let parent_id =
        EventId::from_hex(&parent.id).map_err(|e| format!("Invalid parent event ID: {}", e))?;
    let parent_pk =
        PublicKey::from_hex(&parent.pubkey).map_err(|e| format!("Invalid parent pubkey: {}", e))?;

    let upper_e_tag = parent
        .event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("E"));
    let lower_e_tag = parent
        .event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("e"));

    let parsed_root_id = upper_e_tag
        .and_then(|t| t.as_slice().get(1))
        .and_then(|raw| EventId::from_hex(raw.trim()).ok());
    let root_relay_hint = upper_e_tag
        .and_then(|t| t.as_slice().get(2))
        .and_then(|raw| RelayUrl::parse(raw.trim()).ok());
    let parent_relay_hint = lower_e_tag
        .and_then(|t| t.as_slice().get(2))
        .and_then(|raw| RelayUrl::parse(raw.trim()).ok())
        .or_else(|| root_relay_hint.clone());

    let root_scope_id = parsed_root_id
        .map(|id| id.to_hex())
        .or_else(|| parent.parent_id.clone())
        .unwrap_or_else(|| parent.id.clone());

    let is_nip7d = parent.wire_kind == nostrblue_protocol::topics::KIND_NIP7D_THREAD
        || parent.event.tags.iter().any(|t| {
            t.single_letter_tag() == Some(SingleLetterTag::from_char('K').unwrap())
                && t.content() == Some("11")
        });

    let builder = if is_nip7d {
        let root_event_id = if parent.wire_kind == nostrblue_protocol::topics::KIND_NIP7D_THREAD {
            parent_id
        } else {
            parsed_root_id.unwrap_or(parent_id)
        };
        let root_pk = if parent.wire_kind == nostrblue_protocol::topics::KIND_NIP7D_THREAD {
            parent_pk
        } else {
            parent
                .event
                .tags
                .iter()
                .find(|t| t.as_slice().first().map(String::as_str) == Some("P"))
                .and_then(|t| t.as_slice().get(1))
                .and_then(|raw| PublicKey::from_hex(raw.trim()).ok())
                .or_else(|| {
                    upper_e_tag
                        .and_then(|t| t.as_slice().get(3))
                        .and_then(|raw| PublicKey::from_hex(raw.trim()).ok())
                })
                .unwrap_or(parent_pk)
        };
        let root_target = CommentTarget::event(
            root_event_id,
            Kind::Custom(nostrblue_protocol::topics::KIND_NIP7D_THREAD),
            Some(root_pk),
            root_relay_hint.map(Cow::Owned),
        );
        let parent_target = CommentTarget::event(
            parent_id,
            Kind::from_u16(parent.wire_kind),
            Some(parent_pk),
            parent_relay_hint.map(Cow::Owned),
        );
        CommentBuilder::new(content, parent_target)
            .root(root_target)
            .into_event_builder()
            .tag(Tag::hashtag(&parent.topic))
    } else {
        let comment_to = CommentTarget::event(
            parent_id,
            Kind::from_u16(parent.wire_kind),
            Some(parent_pk),
            parent_relay_hint.map(Cow::Owned),
        );
        let root_cid = extract_root_external_content(&parent.event)
            .unwrap_or_else(|| ExternalContentId::Hashtag(parent.topic.clone()));
        let root = CommentTarget::external(Cow::Owned(root_cid), None);
        CommentBuilder::new(content, comment_to)
            .root(root)
            .into_event_builder()
    };

    Ok((builder, root_scope_id))
}

/// Reply to either a NIP-22 `kind 1111` topic post OR a NIP-7D `kind 11` thread root,
/// with optional Anonymous Mode (`SessionPerThread` / `FreshBurner`) and NIP-13 PoW.
pub async fn reply_to_topic_post_with_options(
    parent: &TopicPost,
    content: &str,
    media_urls: Vec<String>,
    options: TopicPublishOptions,
) -> std::result::Result<String, String> {
    let (mut builder, root_scope_id) = build_topic_reply_builder(parent, content)?;

    for url in &media_urls {
        if let Some(fields) = crate::stores::media::imeta::peek_imeta_fields_for(url) {
            builder = builder.tag(Tag::custom("imeta", fields));
            continue;
        }
        let mut imeta_fields = vec![format!("url {}", url)];
        if let Some(mime) = crate::stores::nostr_client::detect_mime_type(url) {
            imeta_fields.push(format!("m {}", mime));
        }
        if imeta_fields.len() >= 2 {
            builder = builder.tag(Tag::custom("imeta", imeta_fields));
        }
    }

    let event = if options.anon_mode != AnonMode::Off {
        let keys = resolve_anon_keys(options.anon_mode, &format!("thread:{root_scope_id}"));
        let now = crate::platform::timestamp::now_secs();
        let ev = nostrblue_protocol::topics::sign_ephemeral_with_pow(
            builder,
            &keys,
            now,
            options.pow_bits,
        )?;
        crate::stores::publish_queue::enqueue_and_await(
            ev.clone(),
            crate::stores::publish_queue::types::QueueEventType::Topic,
            None,
            std::collections::HashMap::new(),
        )
        .await?;
        ev
    } else {
        crate::stores::publish_queue::enqueue_builder(
            builder,
            crate::stores::publish_queue::types::QueueEventType::Topic,
        )
        .await
        .map_err(|e| format!("Failed to sign reply: {}", e))?
    };

    let event_id = event.id.to_hex();
    if let Some(parsed) = parse_topic_post(&event) {
        cache_topic_post(parsed);
    }
    log::info!("Topic reply published: {}", event_id);
    Ok(event_id)
}

pub async fn vote_on_post(
    post: &TopicPost,
    direction: VoteDirection,
) -> std::result::Result<(String, VoteCounts), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let event_id = EventId::from_hex(&post.id).map_err(|e| format!("Invalid event ID: {}", e))?;
    let pubkey = PublicKey::from_hex(&post.pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;

    let target = ReactionTarget {
        event_id,
        public_key: pubkey,
        coordinate: None,
        kind: Some(Kind::from_u16(post.wire_kind)),
        relay_hint: None,
    };

    let reaction = match direction {
        VoteDirection::Up => "+",
        VoteDirection::Down => "-",
    };

    let builder = ReactionBuilder::new(target, reaction).into_event_builder();

    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Topic,
    )
    .await
    .map_err(|e| format!("Failed to sign vote: {}", e))?;

    let event_id = event.id.to_hex();
    if !crate::stores::auth_store::session_current(session_gen) {
        return Ok((event_id, get_cached_votes(&post.id).unwrap_or_default()));
    }

    let mut counts = get_cached_votes(&post.id).unwrap_or_default();
    if let Some(prev) = counts.user_vote {
        match prev {
            VoteDirection::Up => counts.upvotes = counts.upvotes.saturating_sub(1),
            VoteDirection::Down => counts.downvotes = counts.downvotes.saturating_sub(1),
        }
    }
    match direction {
        VoteDirection::Up => counts.upvotes += 1,
        VoteDirection::Down => counts.downvotes += 1,
    }
    counts.user_vote = Some(direction);
    cache_votes(&post.id, counts.clone());

    log::info!("Vote {} on post {}", reaction, event_id);
    Ok((event_id, counts))
}

/// The tag that lists `topic` in the subscriptions (kind 10073): the NIP-22
/// external-content tag for a hashtag, uppercase as the kind is written.
fn subscription_tag(topic: &str) -> Tag {
    Tag::from(Nip22Tag::ExternalContent {
        content: ExternalContentId::Hashtag(topic.to_string()),
        hint: None,
        uppercase: true,
    })
}

/// Whether `tag` lists `topic` in the subscriptions, read the way
/// [`parse_subscriptions`] reads them.
fn names_subscription(topic: &str) -> impl Fn(&Tag) -> bool + Send + Sync + 'static {
    let topic = topic.to_string();
    move |tag| {
        matches!(
            Nip22Tag::try_from(tag),
            Ok(Nip22Tag::ExternalContent {
                content: ExternalContentId::Hashtag(name),
                uppercase: true,
                ..
            }) if name == topic
        )
    }
}

/// Publish one change to the subscriptions on their newest verified version.
async fn publish_subscriptions_change(
    mutation: ListMutation,
) -> std::result::Result<Published, String> {
    publish_verified_replaceable(
        Kind::Custom(KIND_TOPIC_SUBSCRIPTION),
        None,
        mutation,
        QueueEventType::Topic,
    )
    .await
    .map_err(|e| e.to_string())
}

/// Subscribe to a topic: one entry added to the list, the rest kept. An
/// entry already naming the topic is left as it is.
pub async fn subscribe_to_topic(topic: &str) -> std::result::Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    publish_subscriptions_change(ListMutation::add_tag_unless(
        subscription_tag(topic),
        names_subscription(topic),
    ))
    .await?;
    if crate::stores::auth_store::session_current(session_gen)
        && dioxus::core::Runtime::try_current().is_some()
    {
        SUBSCRIBED_TOPICS.write().insert(topic.to_string());
    }
    log::info!("Subscribed to topic #{}", topic);
    Ok(())
}

/// Unsubscribe: the entries naming the topic removed, the rest kept.
pub async fn unsubscribe_from_topic(topic: &str) -> std::result::Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    publish_subscriptions_change(ListMutation::remove_where(names_subscription(topic))).await?;
    if crate::stores::auth_store::session_current(session_gen)
        && dioxus::core::Runtime::try_current().is_some()
    {
        SUBSCRIBED_TOPICS.write().remove(topic);
    }
    log::info!("Unsubscribed from topic #{}", topic);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::replaceable_publish::preview_mutation;
    use nostr::event::{EventBuilder, FinalizeEvent};

    fn pinned(id: u8) -> EventId {
        EventId::from_slice(&[id; 32]).unwrap()
    }

    fn slices(tags: &[Tag]) -> Vec<Vec<String>> {
        tags.iter()
            .map(|tag| tag.as_slice().iter().map(|s| s.to_string()).collect())
            .collect()
    }

    fn list(kind: Kind, tags: &[Tag]) -> nostr::event::Event {
        EventBuilder::new(kind, "")
            .tags(tags.to_vec())
            .finalize(&nostr::key::Keys::generate())
            .unwrap()
    }

    /// A pin and an unpin are one entry's worth: the list's other pins and
    /// whatever else it carries stay. The first pin creates the list.
    #[test]
    fn a_pin_is_one_entry_of_a_delta() {
        let base = list(
            Kind::ApplicationSpecificData,
            &[
                Tag::identifier("nostr.blue/topic-pins:rust"),
                Tag::event(pinned(1)),
                Tag::custom("x", ["not-read-by-this-client".to_string()]),
            ],
        );
        let added = preview_mutation(
            Some(&base),
            &add_topic_pin(&pinned(2).to_hex()).unwrap(),
            Some("nostr.blue/topic-pins:rust"),
        );
        assert_eq!(
            pins_from_tags(added.iter()),
            vec![pinned(1).to_hex(), pinned(2).to_hex()]
        );
        assert_eq!(
            slices(&added),
            vec![
                vec!["d".to_string(), "nostr.blue/topic-pins:rust".to_string()],
                vec!["e".to_string(), pinned(1).to_hex()],
                vec!["x".to_string(), "not-read-by-this-client".to_string()],
                vec!["e".to_string(), pinned(2).to_hex()],
            ]
        );
        let removed = preview_mutation(
            Some(&list(Kind::ApplicationSpecificData, &added)),
            &remove_topic_pin(&pinned(1).to_hex()),
            Some("nostr.blue/topic-pins:rust"),
        );
        assert_eq!(pins_from_tags(removed.iter()), vec![pinned(2).to_hex()]);

        let first = preview_mutation(
            None,
            &add_topic_pin(&pinned(1).to_hex()).unwrap(),
            Some("nostr.blue/topic-pins:rust"),
        );
        assert_eq!(
            slices(&first),
            vec![
                vec!["d".to_string(), "nostr.blue/topic-pins:rust".to_string()],
                vec!["e".to_string(), pinned(1).to_hex()],
            ]
        );
        // An id that is not one is refused before anything is published.
        assert!(add_topic_pin("not-an-id").is_err());
    }

    /// A subscription and an unsubscription are one entry's worth, and what
    /// they write reads back through the list's own parser.
    #[test]
    fn a_subscription_is_one_entry_of_a_delta() {
        let base = list(
            Kind::Custom(KIND_TOPIC_SUBSCRIPTION),
            &[subscription_tag("rust"), subscription_tag("nostr")],
        );
        // Subscribing to a topic already listed changes nothing.
        assert_eq!(
            preview_mutation(Some(&base), &ListMutation::add_tag_unless(subscription_tag("rust"), names_subscription("rust")), None),
            base.tags.iter().cloned().collect::<Vec<_>>()
        );
        let added = preview_mutation(Some(&base), &ListMutation::add_tag_unless(subscription_tag("rustlang"), names_subscription("rustlang")), None);
        assert_eq!(parse_subscriptions(&list(Kind::Custom(KIND_TOPIC_SUBSCRIPTION), &added)), vec!["rust".to_string(), "nostr".to_string(), "rustlang".to_string()]);
        let removed = preview_mutation(Some(&base), &ListMutation::remove_where(names_subscription("rust")), None);
        assert_eq!(parse_subscriptions(&list(Kind::Custom(KIND_TOPIC_SUBSCRIPTION), &removed)), vec!["nostr".to_string()]);
        // A URL entry, which the parser also reads, is not taken for a hashtag.
        let with_url = list(
            Kind::Custom(KIND_TOPIC_SUBSCRIPTION),
            &[subscription_tag("rust"), Tag::from(Nip22Tag::ExternalContent { content: ExternalContentId::Url("https://example.test/c/rust".parse().unwrap()), hint: None, uppercase: true })],
        );
        let removed = preview_mutation(Some(&with_url), &ListMutation::remove_where(names_subscription("rust")), None);
        assert_eq!(slices(&removed).len(), 1);
    }

    #[test]
    fn nip7d_reply_builder_uses_comment_builder_and_resolves_root_author_from_e3() {
        let root_author = nostr::key::Keys::generate();
        let mid_author = nostr::key::Keys::generate();
        let replier = nostr::key::Keys::generate();
        let root_id = pinned(7);
        let relay = "wss://relay.example.com";

        // Intermediate NIP-7D reply carrying `E` with relay hint & root pubkey at index 3,
        // intentionally omitting `P` so we verify `E[3]` fallback resolution.
        let mid_ev = EventBuilder::new(Kind::Comment, "first reply")
            .tags(vec![
                Tag::parse(["E", &root_id.to_hex(), relay, &root_author.public_key().to_hex()])
                    .unwrap(),
                Tag::parse(["K", "11"]).unwrap(),
                Tag::parse(["e", &root_id.to_hex(), relay, &root_author.public_key().to_hex()])
                    .unwrap(),
                Tag::parse(["k", "11"]).unwrap(),
                Tag::hashtag("rust"),
            ])
            .finalize(&mid_author)
            .unwrap();
        let mid_post = parse_topic_post(&mid_ev).expect("should parse mid reply");
        let (builder, scope) =
            build_topic_reply_builder(&mid_post, "second reply").expect("should build");
        assert_eq!(scope, root_id.to_hex());

        let built = builder.finalize(&replier).unwrap();
        let tag_vecs = slices(&built.tags.to_vec());
        let big_e = tag_vecs
            .iter()
            .find(|t| t.first().map(String::as_str) == Some("E"))
            .expect("must have E tag");
        assert_eq!(big_e.get(1).map(String::as_str), Some(root_id.to_hex().as_str()));
        assert_eq!(
            big_e.get(3).map(String::as_str),
            Some(root_author.public_key().to_hex().as_str())
        );
        let big_p = tag_vecs
            .iter()
            .find(|t| t.first().map(String::as_str) == Some("P"))
            .expect("must have P tag");
        assert_eq!(
            big_p.get(1).map(String::as_str),
            Some(root_author.public_key().to_hex().as_str())
        );
        let small_e = tag_vecs
            .iter()
            .find(|t| t.first().map(String::as_str) == Some("e"))
            .expect("must have e tag");
        assert_eq!(
            small_e.get(1).map(String::as_str),
            Some(mid_ev.id.to_hex().as_str())
        );
        assert_eq!(
            small_e.get(3).map(String::as_str),
            Some(mid_author.public_key().to_hex().as_str())
        );
    }
}
