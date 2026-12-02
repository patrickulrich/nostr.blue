//! Bookmarks (NIP-51 kind 10003).
//!
//! The list is one replaceable event holding `e` tags (notes) and `a` tags
//! (articles and other addressable events). Every change is published as a
//! tag delta on the newest version of that event through
//! [`crate::stores::replaceable_publish::publish_verified_replaceable`]: the
//! base is resolved and verified first, and every tag the delta does not
//! name is carried over, so relay hints, `a` bookmarks and another device's
//! changes survive an edit. The local signal is updated optimistically and
//! reverted exactly for the change whose publish failed.
use crate::stores::publish_queue::types::{
    PublishQueueStoreStoreExt, QueueEventStatus, QueueEventType,
};
use crate::stores::replaceable_publish::{
    publish_verified_replaceable, ListMutation, Published, VerifiedPublishError,
};
use crate::stores::{auth_store, nostr_client, publish_queue};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use dioxus_stores::Store;
use nostr::nips::nip01::Coordinate;
use nostr_sdk::prelude::{Event, EventId, Filter, Kind, PublicKey, Tag, Tags};
use std::collections::HashSet;
use std::time::Duration;

#[cfg(all(feature = "web", feature = "desktop"))]
compile_error!("Cannot enable both 'web' and 'desktop' features");

#[cfg(all(feature = "web", feature = "mobile_platform"))]
compile_error!("Cannot enable both 'web' and 'mobile' features");

#[cfg(all(feature = "desktop", feature = "mobile_platform"))]
compile_error!("Cannot enable both 'desktop' and 'mobile' features");

#[cfg(not(any(feature = "web", feature = "desktop", feature = "mobile_platform")))]
compile_error!("Must enable exactly one of 'web', 'desktop', or 'mobile' feature");

/// Store for bookmarked references with fine-grained reactivity
#[derive(Clone, Debug, Default, Store)]
pub struct BookmarkedEventsStore {
    /// Event IDs (hex) and `kind:pubkey:d` coordinates, as written on the wire.
    pub data: Vec<String>,
}
/// Global signal to track bookmarked references
pub static BOOKMARKED_EVENTS: GlobalSignal<Store<BookmarkedEventsStore>> =
    Signal::global(|| Store::new(BookmarkedEventsStore::default()));
/// Sync status for bookmark publishing
#[derive(Clone, Debug, PartialEq)]
pub enum BookmarkSyncStatus {
    /// No pending operations
    Idle,
    /// Publishing to relays in progress
    Syncing,
    /// Publish failed with error message and retry count
    Failed { error: String, retry_count: u32 },
}
/// Global signal to track bookmark sync status
pub static BOOKMARK_SYNC_STATUS: GlobalSignal<BookmarkSyncStatus> =
    Signal::global(|| BookmarkSyncStatus::Idle);

/// One change to the bookmark list, applied as a delta to the newest
/// version of kind 10003.
#[derive(Clone, Debug, PartialEq, Eq)]
enum BookmarkDelta {
    /// Bookmark `reference`: `["e", <id>]` or `["a", <coordinate>]`.
    Add(String),
    /// Remove every tag bookmarking `reference`, whatever else it carries.
    Remove(String),
}

/// Changes whose publish failed, kept for [`retry_bookmark_publish`]. They
/// are reverted in the local signal until then.
static FAILED_DELTAS: std::sync::Mutex<Vec<BookmarkDelta>> = std::sync::Mutex::new(Vec::new());

/// Serializes bookmark-list publishes. The helper's own lock covers signing
/// and enqueueing only; delivery is asynchronous, and the publish queue
/// keeps only the newest queued version of a replaceable event — two
/// changes in flight at once would drop the first.
static PUBLISH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Retries for a publish that failed for a reason that can clear on its own.
const MAX_RETRIES: u32 = 3;
/// How long to wait for the publish queue to deliver an event before the
/// next change is published anyway.
const DELIVERY_WAIT: Duration = Duration::from_secs(10);
const DELIVERY_POLL: Duration = Duration::from_millis(100);

/// Whether `reference` is a `kind:pubkey:d` coordinate rather than an event ID.
fn is_coordinate(reference: &str) -> bool {
    Coordinate::from_kpi_format(reference).is_ok()
}

/// A bookmark reference as kept in [`BOOKMARKED_EVENTS`]: a 32-byte event
/// ID in hex (`e` tag) or a `kind:pubkey:d` coordinate (`a` tag). Anything
/// else is refused, so a malformed reference never reaches the wire.
fn parse_bookmark_reference(reference: &str) -> Result<String, String> {
    if EventId::from_hex(reference).is_ok() || is_coordinate(reference) {
        Ok(reference.to_string())
    } else {
        Err(format!(
            "Invalid bookmark reference '{}': expected an event ID or a kind:pubkey:d coordinate",
            reference
        ))
    }
}

/// The tag kind a reference is bookmarked under.
fn reference_tag_kind(reference: &str) -> &'static str {
    if is_coordinate(reference) {
        "a"
    } else {
        "e"
    }
}

/// The tag that bookmarks `reference` on the wire.
fn bookmark_tag(reference: &str) -> Tag {
    Tag::custom(reference_tag_kind(reference), [reference.to_string()])
}

/// Whether `tag` bookmarks `reference`, whatever else it carries (relay
/// hint, marker). The tag kind must match the reference's, so an event ID
/// never matches a coordinate bookmark.
fn is_bookmark_tag_for(reference: &str, tag: &Tag) -> bool {
    tag.kind() == reference_tag_kind(reference) && tag.content() == Some(reference)
}

/// The remove predicate for `reference`.
fn names_bookmark(reference: &str) -> impl Fn(&Tag) -> bool + Send + Sync + 'static {
    let reference = reference.to_string();
    move |tag| is_bookmark_tag_for(&reference, tag)
}

/// The references a bookmark list event holds — `e` and `a` tags alike —
/// in list order, without duplicates.
fn bookmark_refs_from_tags(tags: &Tags) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut references = Vec::new();
    for tag in tags.iter() {
        if !matches!(tag.kind(), "e" | "a") {
            continue;
        }
        let Some(content) = tag.content() else {
            continue;
        };
        let content = content.to_string();
        if seen.insert(content.clone()) {
            references.push(content);
        }
    }
    references
}

/// Initialize bookmarks by fetching from relays
pub async fn init_bookmarks() -> Result<(), String> {
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    log::info!("Loading bookmarks for {}", pubkey_str);
    let filter = Filter::new().author(pubkey).kind(Kind::Bookmarks).limit(1);
    match nostr_client::fetch(filter, nostr_client::FetchProfile::Std).await {
        Ok(events) => {
            // A replaceable event: when relays disagree, the newest version wins.
            let bookmarks = events
                .into_iter()
                .max_by_key(|event| event.created_at)
                .map(|event| bookmark_refs_from_tags(&event.tags))
                .unwrap_or_default();
            log::info!("Loaded {} bookmarks", bookmarks.len());
            *BOOKMARKED_EVENTS.peek().data().write() = bookmarks;
            Ok(())
        }
        Err(e) => {
            log::error!("Failed to fetch bookmarks: {}", e);
            Err(format!("Failed to fetch bookmarks: {}", e))
        }
    }
}

/// Check if an event is bookmarked
/// Uses peek() to avoid creating subscriptions that could conflict with writes
pub fn is_bookmarked(event_id: &str) -> bool {
    BOOKMARKED_EVENTS
        .peek()
        .data()
        .peek()
        .iter()
        .any(|id| id == event_id)
}

impl BookmarkDelta {
    fn reference(&self) -> &str {
        match self {
            Self::Add(reference) | Self::Remove(reference) => reference,
        }
    }

    /// The change as the helper applies it. An add removes nothing: a tag
    /// already naming the reference is left exactly as it is, relay hint
    /// included. A remove drops only the tags naming the reference.
    fn mutation(&self) -> ListMutation {
        match self {
            Self::Add(reference) => ListMutation::add(bookmark_tag(reference)),
            Self::Remove(reference) => ListMutation::remove_where(names_bookmark(reference)),
        }
    }

    /// Reflect the change in the local signal before it is published.
    fn apply_locally(&self) {
        let mut bookmarks = BOOKMARKED_EVENTS.peek().data().peek().clone();
        match self {
            Self::Add(reference) => {
                if !bookmarks.contains(reference) {
                    bookmarks.push(reference.clone());
                }
            }
            Self::Remove(reference) => bookmarks.retain(|bookmarked| bookmarked != reference),
        }
        *BOOKMARKED_EVENTS.peek().data().write() = bookmarks;
    }

    /// Undo the change in the local signal after its publish failed.
    fn revert_locally(&self) {
        let mut bookmarks = BOOKMARKED_EVENTS.peek().data().peek().clone();
        match self {
            Self::Add(reference) => bookmarks.retain(|bookmarked| bookmarked != reference),
            Self::Remove(reference) => {
                if !bookmarks.contains(reference) {
                    bookmarks.push(reference.clone());
                }
            }
        }
        *BOOKMARKED_EVENTS.peek().data().write() = bookmarks;
    }
}

fn failed_deltas() -> std::sync::MutexGuard<'static, Vec<BookmarkDelta>> {
    FAILED_DELTAS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether a failed publish is worth retrying right away: the relays could
/// not be asked, or no longer serve a list the device still holds. A
/// missing signer, a dismissed signature or an unverifiable base is for
/// the user to resolve.
fn is_transient(error: &VerifiedPublishError) -> bool {
    matches!(
        error,
        VerifiedPublishError::FetchFailed(_) | VerifiedPublishError::EmptyBaseWhileLocalDataExists
    )
}

/// Wait, bounded, for the publish queue to deliver (or give up on) the
/// event a verified publish returned, so the next change resolves its base
/// with this one already in the database: the queue saves an event right
/// before broadcasting it.
async fn wait_for_delivery(event_id: EventId) {
    let event_id = event_id.to_hex();
    let mut waited = Duration::ZERO;
    while publish_queue::PUBLISH_QUEUE
        .peek()
        .events()
        .peek()
        .iter()
        .any(|queued| {
            queued.event_id == event_id
                && matches!(
                    queued.status,
                    QueueEventStatus::Pending | QueueEventStatus::Publishing
                )
        })
    {
        if waited >= DELIVERY_WAIT {
            log::warn!(
                "Bookmark list event {event_id} is still queued after {waited:?}; continuing"
            );
            return;
        }
        crate::platform::timer::sleep(DELIVERY_POLL).await;
        waited += DELIVERY_POLL;
    }
}

/// Publish one change on the newest version of the bookmark list, retrying
/// transient failures with backoff and waiting for delivery.
async fn publish_delta(delta: &BookmarkDelta) -> Result<Published, VerifiedPublishError> {
    let _serialized = PUBLISH_LOCK.lock().await;
    *BOOKMARK_SYNC_STATUS.write() = BookmarkSyncStatus::Syncing;
    let mut retry_count = 0u32;
    let result = loop {
        match publish_verified_replaceable(
            Kind::Bookmarks,
            None,
            delta.mutation(),
            QueueEventType::Bookmark,
        )
        .await
        {
            Err(error) if is_transient(&error) && retry_count < MAX_RETRIES => {
                let delay = Duration::from_millis(1000 << retry_count);
                log::warn!("Bookmark publish failed ({error}); retrying in {delay:?}");
                crate::platform::timer::sleep(delay).await;
                retry_count += 1;
            }
            result => break result,
        }
    };
    match &result {
        Ok(published) => {
            wait_for_delivery(published.event_id).await;
            *BOOKMARK_SYNC_STATUS.write() = BookmarkSyncStatus::Idle;
        }
        Err(error) => {
            *BOOKMARK_SYNC_STATUS.write() = BookmarkSyncStatus::Failed {
                error: error.to_string(),
                retry_count,
            };
        }
    }
    result
}

/// Reflect `delta` in the signal, publish it, and revert it locally if the
/// publish failed — so the UI never shows a bookmark that is not on the
/// user's relays. A publish that changed nothing means the verified list
/// already matched the request and the signal did not: reload it.
async fn apply_delta(delta: BookmarkDelta) -> Result<(), String> {
    delta.apply_locally();
    match publish_delta(&delta).await {
        Ok(published) if published.changed => {
            failed_deltas().retain(|failed| failed.reference() != delta.reference());
            Ok(())
        }
        Ok(_) => {
            failed_deltas().retain(|failed| failed.reference() != delta.reference());
            if let Err(e) = init_bookmarks().await {
                log::warn!("Could not reload bookmarks after an unchanged publish: {e}");
            }
            Ok(())
        }
        Err(error) => {
            delta.revert_locally();
            failed_deltas().push(delta);
            Err(error.to_string())
        }
    }
}

/// Add event to bookmarks
///
/// # Arguments
/// * `event_id` - The event ID to bookmark, or a `kind:pubkey:d` coordinate
pub async fn bookmark_event(event_id: String) -> Result<(), String> {
    let reference = parse_bookmark_reference(&event_id)?;
    if is_bookmarked(&reference) {
        return Ok(());
    }
    apply_delta(BookmarkDelta::Add(reference)).await
}

/// Remove event from bookmarks
///
/// # Arguments
/// * `event_id` - The bookmarked event ID or `kind:pubkey:d` coordinate
pub async fn unbookmark_event(event_id: String) -> Result<(), String> {
    let reference = parse_bookmark_reference(&event_id)?;
    apply_delta(BookmarkDelta::Remove(reference)).await
}

/// Undo, in the local signal, every change whose publish failed (they were
/// reverted as they failed) and clear the failure.
#[allow(dead_code)]
pub fn rollback_bookmarks() {
    let deltas = std::mem::take(&mut *failed_deltas());
    for delta in &deltas {
        delta.revert_locally();
    }
    *BOOKMARK_SYNC_STATUS.write() = BookmarkSyncStatus::Idle;
}

/// Retry the changes whose publish failed, in order. Each is applied
/// optimistically again and reverted again if it still fails; the changes
/// after a failing one stay queued for the next retry.
#[allow(dead_code)]
pub async fn retry_bookmark_publish() {
    let mut pending = std::mem::take(&mut *failed_deltas());
    while let Some(delta) = pending.first().cloned() {
        pending.remove(0);
        if apply_delta(delta).await.is_err() {
            // `apply_delta` queued the failing change again; keep the rest with it.
            failed_deltas().extend(pending);
            return;
        }
    }
}

/// Dismiss the failure: the failed changes stay undone and are forgotten.
#[allow(dead_code)]
pub fn dismiss_bookmark_error() {
    failed_deltas().clear();
    *BOOKMARK_SYNC_STATUS.write() = BookmarkSyncStatus::Idle;
}

/// Reset the in-memory list for the logout registry
/// (`stores::account_reset`): the optimistic signal, the sync status and the
/// failed deltas — a change that failed for the account being logged out
/// must not be retried, and so published, under the next account's key. The
/// kind-10003 event on the relays is untouched; the next login reloads it.
pub fn reset_bookmarks() {
    *BOOKMARKED_EVENTS.peek().data().write() = Vec::new();
    *BOOKMARK_SYNC_STATUS.write() = BookmarkSyncStatus::Idle;
    failed_deltas().clear();
}

/// Fetch bookmarked events with pagination support
///
/// Only event-ID bookmarks are fetched; coordinate (`a`) bookmarks resolve
/// through their own address. `skip` and `limit` therefore count the
/// event-ID bookmarks, which is what callers page through.
///
/// # Arguments
/// * `skip` - Number of event-ID bookmarks to skip (for pagination)
/// * `limit` - Maximum number of event-ID bookmarks to fetch (None = fetch all remaining)
pub async fn fetch_bookmarked_events_paginated(
    skip: usize,
    limit: Option<usize>,
) -> Result<Vec<Event>, String> {
    let event_id_bookmarks: Vec<String> = BOOKMARKED_EVENTS
        .peek()
        .data()
        .peek()
        .iter()
        .filter(|id| !is_coordinate(id))
        .cloned()
        .collect();
    if event_id_bookmarks.is_empty() {
        return Ok(Vec::new());
    }
    let page: &[String] = if skip >= event_id_bookmarks.len() {
        &[]
    } else {
        let end = if let Some(lim) = limit {
            (skip + lim).min(event_id_bookmarks.len())
        } else {
            event_id_bookmarks.len()
        };
        &event_id_bookmarks[skip..end]
    };
    if page.is_empty() {
        return Ok(Vec::new());
    }
    let mut event_ids: Vec<EventId> = Vec::with_capacity(page.len());
    for (index, id) in page.iter().enumerate() {
        match EventId::from_hex(id) {
            Ok(event_id) => event_ids.push(event_id),
            Err(e) => {
                log::warn!(
                    "fetch_bookmarked_events: skipping malformed bookmark ID at index {}: '{}' (error: {})",
                    skip + index,
                    id,
                    e
                );
            }
        }
    }
    if event_ids.is_empty() {
        // An empty `ids` filter constrains nothing; never send one.
        return Ok(Vec::new());
    }
    log::info!("Fetching {} bookmarked event IDs", event_ids.len());
    for id in &event_ids {
        log::info!("  Requesting event: {}", id.to_hex());
    }
    let filter = Filter::new().ids(event_ids.clone());
    match nostr_client::fetch(filter.clone(), nostr_client::FetchProfile::Slow).await
    {
        Ok(events) => {
            let mut event_vec: Vec<Event> = events;
            event_vec.sort_by_key(|b| std::cmp::Reverse(b.created_at));
            log::info!(
                "Fetched {} bookmarked events (skip: {}, limit: {:?})",
                event_vec.len(),
                skip,
                limit
            );
            let found_ids: Vec<String> = event_vec.iter().map(|e| e.id.to_hex()).collect();
            for id in &event_ids {
                let hex = id.to_hex();
                if found_ids.contains(&hex) {
                    log::info!("  ✓ Found event: {}", hex);
                } else {
                    log::warn!("  ✗ Missing event: {} (not found on relays)", hex);
                }
            }
            Ok(event_vec)
        }
        Err(e) => {
            log::error!("Failed to fetch bookmarked events: {}", e);
            Err(format!("Failed to fetch bookmarked events: {}", e))
        }
    }
}

/// Get the total number of bookmarks
pub fn get_bookmarks_count() -> usize {
    BOOKMARKED_EVENTS.peek().data().peek().len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::key::Keys;

    const ARTICLE: &str =
        "30023:63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a:an-article";

    fn id(byte: u8) -> String {
        EventId::from_slice(&[byte; 32]).unwrap().to_hex()
    }

    fn tag(parts: &[&str]) -> Tag {
        Tag::parse(parts.iter().copied()).unwrap()
    }

    fn list_event(tags: &[Tag]) -> Event {
        EventBuilder::new(Kind::Bookmarks, "")
            .tags(tags.to_vec())
            .finalize(&Keys::generate())
            .unwrap()
    }

    #[test]
    fn read_path_keeps_event_and_coordinate_bookmarks() {
        let (note, hinted) = (id(1), id(2));
        let event = list_event(&[
            tag(&["alt", "Bookmarks"]),
            tag(&["e", &note]),
            tag(&["e", &hinted, "wss://relay.example", "bookmark"]),
            tag(&["a", ARTICLE]),
            tag(&["t", "not-a-bookmark"]),
            tag(&["e", &note]), // duplicate
            tag(&["e"]),        // no reference
        ]);
        assert_eq!(
            bookmark_refs_from_tags(&event.tags),
            vec![note, hinted, ARTICLE.to_string()]
        );
        assert!(bookmark_refs_from_tags(&list_event(&[]).tags).is_empty());
    }

    #[test]
    fn a_reference_is_bookmarked_under_its_own_tag_kind() {
        let note = id(1);
        assert_eq!(bookmark_tag(&note).to_vec(), vec!["e", note.as_str()]);
        assert_eq!(bookmark_tag(ARTICLE).to_vec(), vec!["a", ARTICLE]);

        let names_note = names_bookmark(&note);
        assert!(names_note(&tag(&["e", &note])));
        assert!(names_note(&tag(&["e", &note, "wss://relay.example", "bookmark"])));
        assert!(names_bookmark(ARTICLE)(&tag(&["a", ARTICLE, "wss://relay.example"])));
        // Never the other kind, never another reference, never a `p` tag.
        assert!(!names_note(&tag(&["a", &note])));
        assert!(!names_bookmark(ARTICLE)(&tag(&["e", ARTICLE])));
        assert!(!names_note(&tag(&["e", &id(2)])));
        assert!(!names_note(&tag(&["p", ARTICLE])));
    }

    #[test]
    fn malformed_references_are_refused_before_any_publish() {
        assert_eq!(parse_bookmark_reference(&id(1)).unwrap(), id(1));
        assert_eq!(parse_bookmark_reference(ARTICLE).unwrap(), ARTICLE);
        for bad in [
            "",
            "hello",
            "note1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq",
            "30023:63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a",
            "30023:not-a-pubkey:x",
        ] {
            assert!(parse_bookmark_reference(bad).is_err(), "{bad}");
        }
    }
}
