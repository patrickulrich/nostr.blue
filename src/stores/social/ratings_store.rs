//! Mainstream Generic Entity Ratings Store (`kind 34259`)
//!
//! Queries both `"<mark>:<target>"` AND bare `"<target>"` `#d` tags (plus optional `#a`)
//! for cross-client interoperability, deduplicating per author by newest event.

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client;
use crate::stores::publish_queue;
use crate::stores::publish_queue::types::QueueEventType;
use dioxus::prelude::*;
use nostr::event::{EventBuilder, EventId, Kind, Tag};
use nostr::filter::{Filter, SingleLetterTag};
use nostr::key::PublicKey;
use nostr::nips::nip01::{Coordinate, Nip01Tag};
use nostrblue_protocol::ratings::{
    aggregate_ratings, canonical_rating_d_tag, deduplicate_ratings_for_target,
    format_normalized_rating, format_star_tag, parse_entity_rating, query_d_tags_for_target,
    EntityRatingRecord, RatingAggregate, RatingMark, KIND_ENTITY_RATING,
};
use std::time::Duration;

/// O(1) reactive cache of deduplicated `kind 34259` ratings keyed by canonical `"<mark>:<target>"`.
pub static RATINGS_BY_TARGET: GlobalEntityStore<String, Vec<EntityRatingRecord>> =
    Global::new(|| EntityMap::new(512));

pub fn clear_ratings_cache() {
    if dioxus::core::Runtime::try_current().is_some() {
        RATINGS_BY_TARGET.resolve().clear_entries();
    }
}

/// Read cached ratings for `(mark, target)` reactively (O(1)).
pub fn get_ratings_tracked(mark: &RatingMark, target: &str) -> Vec<EntityRatingRecord> {
    if dioxus::core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    let key = canonical_rating_d_tag(mark, target);
    RATINGS_BY_TARGET
        .resolve()
        .get_tracked(&key)
        .unwrap_or_default()
}

/// Aggregate cached ratings for `(mark, target)` reactively (O(1)).
pub fn get_rating_aggregate_tracked(mark: &RatingMark, target: &str) -> RatingAggregate {
    let list = get_ratings_tracked(mark, target);
    aggregate_ratings(&list)
}

/// Fetch `kind 34259` ratings from local DB + relays for a target (queries prefixed + bare `#d` and `#a`).
pub async fn fetch_ratings_for_target(
    mark: &RatingMark,
    target: &str,
) -> Result<Vec<EntityRatingRecord>, String> {
    let d_tags = query_d_tags_for_target(mark, target);
    if d_tags.is_empty() {
        return Ok(Vec::new());
    }
    let filter_d = Filter::new()
        .kind(Kind::Custom(KIND_ENTITY_RATING))
        .identifiers(d_tags.clone())
        .limit(200);
    let mut events = nostr_client::fetch_events_db_merge(filter_d, Duration::from_secs(8)).await?;

    // Also query `#a` when target is an addressable coordinate (`kind:pk:d`).
    let bare = d_tags.last().cloned().unwrap_or_default();
    if Coordinate::parse(&bare).is_ok()
        && let Ok(tag_a) = SingleLetterTag::from_char('a')
    {
        let filter_a = Filter::new()
            .kind(Kind::Custom(KIND_ENTITY_RATING))
            .custom_tag(tag_a, bare)
            .limit(200);
        if let Ok(more) = nostr_client::fetch_events_db_merge(filter_a, Duration::from_secs(6)).await {
            events.extend(more);
        }
    }

    let parsed: Vec<EntityRatingRecord> = events.iter().filter_map(parse_entity_rating).collect();
    let cache_key = canonical_rating_d_tag(mark, target);
    let deduped = deduplicate_ratings_for_target(parsed, &cache_key);
    if dioxus::core::Runtime::try_current().is_some() {
        RATINGS_BY_TARGET
            .resolve()
            .insert_entry(cache_key, deduped.clone());
    }
    Ok(deduped)
}

/// Publish a `kind 34259` entity rating/review with unambiguous multi-client tags (`d`, `m`, `rating`, `s`, `a`/`A`, `e`, `k`, `p`, `c`).
pub async fn publish_entity_rating(
    mark: RatingMark,
    target: &str,
    stars: f64,
    review_text: String,
    target_event_id: Option<&str>,
    target_kind: Option<u16>,
    target_author_pubkey: Option<&str>,
) -> Result<EntityRatingRecord, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in to publish a rating.".to_string());
    }
    let d_tag = canonical_rating_d_tag(&mark, target);
    let bare = target
        .trim()
        .strip_prefix(&format!("{}:", mark.as_str()))
        .unwrap_or(target.trim());
    let review_clean = review_text.trim().to_string();

    let mut tags = vec![
        Tag::identifier(&d_tag),
        Tag::custom("m", vec![mark.as_str().to_string()]),
        Tag::custom("rating", vec![format_normalized_rating(stars)]),
        Tag::custom("s", vec![format_star_tag(stars)]),
        Tag::custom(
            "c",
            vec![if review_clean.is_empty() { "false" } else { "true" }.to_string()],
        ),
    ];

    if let Ok(coord) = Coordinate::parse(bare) {
        tags.push(Tag::from(Nip01Tag::Coordinate {
            coordinate: coord.clone(),
            relay_hint: None,
        }));
        tags.push(Tag::custom(
            "A",
            vec![format!(
                "{}:{}:{}",
                coord.kind.as_u16(),
                coord.public_key.to_hex(),
                coord.identifier
            )],
        ));
    }
    if let Some(eid_hex) = target_event_id
        && let Ok(eid) = EventId::from_hex(eid_hex)
    {
        tags.push(Tag::event(eid));
    }
    if let Some(k) = target_kind {
        tags.push(Tag::custom("k", vec![k.to_string()]));
    }
    if let Some(pk_hex) = target_author_pubkey
        && let Ok(pk) = PublicKey::parse(pk_hex)
    {
        tags.push(Tag::public_key(pk));
    }

    let builder = EventBuilder::new(Kind::Custom(KIND_ENTITY_RATING), review_clean).tags(tags);
    let event =
        publish_queue::enqueue_builder(builder, QueueEventType::Other("rating".to_string()))
            .await?;
    let record = parse_entity_rating(&event).ok_or("Failed to parse published rating")?;

    if dioxus::core::Runtime::try_current().is_some() {
        let mut existing = RATINGS_BY_TARGET
            .resolve()
            .peek_entry(&d_tag)
            .unwrap_or_default();
        existing.push(record.clone());
        let deduped = deduplicate_ratings_for_target(existing, &d_tag);
        RATINGS_BY_TARGET.resolve().insert_entry(d_tag, deduped);
    }
    Ok(record)
}
