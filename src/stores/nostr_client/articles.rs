//! Long-form (kind 30023)
//!
//! Functions for fetching and publishing long-form articles (NIP-23).
use super::fetching::{fetch_events_db_merge, get_client};
use super::signals::HAS_SIGNER;
use super::types::PublishResult;
use crate::stores::relay;
use dioxus::prelude::ReadableExt;
use nostr_sdk::prelude::*;
use std::time::Duration;
/// Pagination window for article feed REQs: each paginated load (`until` set)
/// is bounded to this span below the cursor. Articles are sparse, so an
/// `until`-only filter would return unbounded-old pages from both the local
/// DB and relays (mirrors the kind-1 feed's `pagination_since_floor`; the
/// feed walks back one window per page, so depth is unbounded over pages).
pub const ARTICLES_PAGINATION_WINDOW_SECS: u64 = 7 * 24 * 3600;
/// Fetch one raw page of articles (kind 30023 - NIP-23 long-form content),
/// newest first.
///
/// Raw window semantics: no address-level dedup and no truncation — pages
/// are the union across all READ relays plus the local DB (so they may
/// exceed `limit`), and dropping events here would corrupt the caller's
/// pagination cursor. Address dedup and ordering belong to the render layer.
pub async fn fetch_articles(
    limit: usize,
    until: Option<u64>,
) -> std::result::Result<Vec<nostr::event::Event>, String> {
    log::info!(
        "Fetching articles with limit: {}, until: {:?}",
        limit,
        until
    );
    use nostr::event::{Kind};
    use nostr::filter::{Filter};
    use nostr::types::time::{Timestamp};
    let mut filter = Filter::new().kind(Kind::LongFormTextNote).limit(limit);
    if let Some(until_timestamp) = until {
        filter = filter
            .until(Timestamp::from(until_timestamp))
            .since(Timestamp::from(
                until_timestamp.saturating_sub(ARTICLES_PAGINATION_WINDOW_SECS),
            ));
    }
    match fetch_events_db_merge(filter, Duration::from_secs(10)).await {
        Ok(mut events) => {
            events.sort_by_key(|b| std::cmp::Reverse(b.created_at));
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
/// Publish a long-form article (Kind 30023) with relay feedback
/// NIP-23: https://github.com/nostr-protocol/nips/blob/master/23.md
pub async fn publish_article_tracked(
    title: String,
    summary: String,
    content: String,
    identifier: String,
    cover_image: String,
    hashtags: Vec<String>,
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
        tags.push(Tag::custom(
            "summary",
            vec![summary.to_string()],
        ));
    }
    if !cover_image.is_empty() {
        tags.push(Tag::custom(
            "image",
            vec![cover_image.to_string()],
        ));
    }
    // NIP-23: preserve original `published_at` when updating an existing article
    // with the same `(author, d-tag)` coordinate so edits do not rewrite the
    // publication date.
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
    let timestamp = existing_published_at
        .unwrap_or_else(|| nostr::types::time::Timestamp::now().as_secs().to_string());
    tags.push(Tag::custom("published_at", vec![timestamp]));
    use std::collections::HashSet;
    let mut seen = HashSet::new();
    let sanitized: Vec<String> = hashtags
        .into_iter()
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty() && seen.insert(h.clone()))
        .collect();
    for hashtag in sanitized {
        tags.push(Tag::hashtag(hashtag));
    }
    let builder = nostr::event::EventBuilder::new(nostr::event::Kind::LongFormTextNote, content).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign article: {}", e))?;
    // Persist to the local database immediately so DB-first fetches (e.g. the
    // articles feed) return the article before the publish queue processor
    // runs (~2s tick) and before relays confirm. The pool only saves on its
    // own send path (pool/mod.rs `save_event` before send), which races the
    // user navigating to the feed.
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
