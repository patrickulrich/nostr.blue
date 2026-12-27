//! Long-form (kind 30023)
//!
//! Functions for fetching and publishing long-form articles (NIP-23).
use nostrblue_protocol::CompactSortExt;
use super::fetching::{fetch_events_db_merge, get_client};
use super::signals::HAS_SIGNER;
use super::types::PublishResult;
use crate::stores::relay;
use dioxus::prelude::ReadableExt;
use nostr_sdk::prelude::*;
use std::time::Duration;
/// Fetch one raw page of articles (kind 30023 - NIP-23 long-form content),
/// newest first.
///
/// Raw window semantics: no address-level dedup and no truncation — pages
/// are the union across all READ relays plus the local DB (so they may
/// exceed `limit`), and dropping events here would corrupt the caller's
/// pagination cursor. Address dedup and ordering belong to the render layer.
///
/// Articles are sparse across authors and time, so paginated REQs intentionally
/// omit a hard `.since()` floor: relays return up to `limit` articles at or
/// before `until`, allowing seamless pagination across multi-week quiet gaps.
pub async fn fetch_articles(
    limit: usize,
    until: Option<u64>,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    log::info!(
        "Fetching articles with limit: {}, until: {:?}",
        limit,
        until
    );
    use nostr::event::Kind;
    use nostr::filter::Filter;
    use nostr::types::time::Timestamp;
    let mut filter = Filter::new().kind(Kind::LongFormTextNote).limit(limit);
    if let Some(until_timestamp) = until {
        filter = filter.until(Timestamp::from(until_timestamp));
    }
    match fetch_events_db_merge(filter, Duration::from_secs(10)).await {
        Ok(mut events) => {
            events.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
            log::info!("Fetched {} articles", events.len());
            Ok(events)
        }
        Err(e) => {
            log::error!("Failed to fetch articles: {}", e);
            Err(format!("Failed to fetch articles: {}", e))
        }
    }
}
/// Fetch addressable event by coordinate with relay hints
/// Two-phase loading: DB first (instant), then relay (if not found or for freshness)
/// Delegates to relay::connection::fetch_event_by_coordinate_with_relays
pub async fn fetch_event_by_coordinate_with_relays(
    kind: u16,
    pubkey: String,
    identifier: String,
    relay_hints: Vec<String>,
) -> std::result::Result<Option<nostr::event::Event>, String> {
    let client = get_client().ok_or("Client not initialized")?;
    relay::fetch_event_by_coordinate_with_relays(&client, kind, &pubkey, &identifier, relay_hints)
        .await
}
/// Fetch recent NIP-23 long-form articles authored by `author` (deduped by address, recipes excluded).
pub async fn fetch_articles_by_author(
    author: PublicKey,
    limit: usize,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    let filter = Filter::new()
        .kind(Kind::LongFormTextNote)
        .author(author)
        .limit(limit);
    let mut events = fetch_events_db_merge(filter, Duration::from_secs(8)).await?;
    events.retain(|e| !crate::utils::recipe::is_recipe_event(e));
    let mut by_addr: std::collections::HashMap<String, nostr::event::Event> =
        std::collections::HashMap::new();
    for ev in events {
        let key = crate::utils::article_meta::get_coordinate(&ev)
            .unwrap_or_else(|| ev.id.to_hex());
        by_addr
            .entry(key)
            .and_modify(|cur| {
                if ev.created_at > cur.created_at {
                    *cur = ev.clone();
                }
            })
            .or_insert(ev);
    }
    let mut deduped: Vec<nostr::event::Event> = by_addr.into_values().collect();
    deduped.sort_compact_by_key(|e| std::cmp::Reverse(crate::utils::article_meta::get_published_at(e)));
    Ok(deduped)
}

/// Publish or update a long-form article (Kind 30023), optionally preserving an
/// explicit `published_at` timestamp (for editing existing published essays).
#[allow(clippy::too_many_arguments)]
pub async fn publish_article_with_options_and_published_at(
    title: String,
    summary: String,
    content: String,
    identifier: String,
    cover_image: String,
    hashtags: Vec<String>,
    options: super::publish_options::PublishOptions,
    published_at_override: Option<u64>,
) -> std::result::Result<PublishResult, String> {
    let client = get_client().ok_or("Client not initialized")?;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    let identifier = identifier.trim();
    let title = title.trim();
    let summary = summary.trim();
    let cover_image = cover_image.trim();
    if identifier.is_empty() {
        return Err("Identifier cannot be empty".to_string());
    }
    if title.is_empty() {
        return Err("Title cannot be empty".to_string());
    }
    log::info!("Publishing article: {}", title);
    use nostr::event::Tag;
    let mut tags = vec![
        Tag::identifier(identifier.to_string()),
        Tag::custom("title", vec![title.to_string()]),
    ];
    if !summary.is_empty() {
        tags.push(Tag::custom("summary", vec![summary.to_string()]));
    }
    if !cover_image.is_empty() {
        tags.push(Tag::custom("image", vec![cover_image.to_string()]));
    }
    let existing_published_at = if let Ok(author) = super::polls::get_cached_pubkey() {
        let filter = Filter::new()
            .author(author)
            .kind(Kind::LongFormTextNote)
            .identifier(identifier)
            .limit(1);
        client
            .database()
            .query(filter)
            .await
            .ok()
            .and_then(|events| events.into_iter().max_by_key(|e| e.created_at))
            .and_then(|event| {
                event
                    .tags
                    .iter()
                    .find(|t| t.kind() == "published_at")
                    .and_then(|t| t.content())
                    .filter(|s| s.parse::<u64>().is_ok())
                    .map(|s| s.to_string())
            })
    } else {
        None
    };
    let timestamp = published_at_override
        .map(|ts| ts.to_string())
        .or(existing_published_at)
        .unwrap_or_else(|| crate::platform::timestamp::now_secs().to_string());
    tags.push(Tag::custom("published_at", vec![timestamp]));
    for hashtag in super::publish_options::normalize_hashtags(hashtags) {
        tags.push(Tag::hashtag(hashtag));
    }
    tags.extend(super::publish_options::extract_text_enrichment_tags(&content));
    tags.extend(options.to_nostr_tags());
    super::publish_options::dedupe_p_tags(&mut tags);
    let builder = nostr::event::EventBuilder::new(nostr::event::Kind::LongFormTextNote, content).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign article: {}", e))?;
    let _ = client.database().save_event(&event).await;
    let queue_id = crate::stores::publish_queue::enqueue(
        event.clone(),
        crate::stores::publish_queue::types::QueueEventType::Article,
        None,
        std::collections::HashMap::new(),
    )
    .await;
    let result = PublishResult::queued_with_event(queue_id, event);
    log::info!("Article '{}' queued: {}", title, result.event_id);
    Ok(result)
}
