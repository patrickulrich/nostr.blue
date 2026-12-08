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
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::replaceable_publish::{
    ListChange, ListMutation, ListSyncCell, ListSyncStatus, OptimisticList, OptimisticListSync,
};
use crate::stores::{auth_store, nostr_client};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use dioxus_stores::Store;
use nostr::nips::nip01::Coordinate;
use nostr_sdk::prelude::{Event, EventId, Filter, Kind, PublicKey, Tag, Tags};
use std::collections::HashSet;
use std::future::Future;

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
/// Global signal to track bookmark sync status
pub static BOOKMARK_SYNC_STATUS: GlobalSignal<ListSyncStatus> =
    Signal::global(|| ListSyncStatus::Idle);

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

/// The bookmark list as [`OptimisticListSync`] drives it.
struct BookmarkList;

/// The list's bookkeeping for the shared sync.
static SYNC: ListSyncCell<String> = ListSyncCell::new();

type ListSync = OptimisticListSync<BookmarkList>;

impl OptimisticList for BookmarkList {
    type Entry = String;
    const KIND: Kind = Kind::Bookmarks;
    const EVENT_TYPE: QueueEventType = QueueEventType::Bookmark;
    const NAME: &'static str = "bookmark list";

    fn read() -> Vec<String> {
        BOOKMARKED_EVENTS.peek().data().peek().clone()
    }
    fn write(bookmarks: Vec<String>) {
        *BOOKMARKED_EVENTS.peek().data().write() = bookmarks;
    }
    fn set_status(status: ListSyncStatus) {
        *BOOKMARK_SYNC_STATUS.write() = status;
    }
    fn reload() -> impl Future<Output = Result<(), String>> {
        init_bookmarks()
    }

    /// An add removes nothing: a tag already naming the reference is left
    /// exactly as it is, relay hint included. A remove drops only the tags
    /// naming the reference — whatever else they carry, and only under the
    /// reference's own tag kind, so an event ID never matches a coordinate.
    fn mutation(change: &ListChange<String>) -> ListMutation {
        match change {
            ListChange::Add(reference) => ListMutation::add(bookmark_tag(reference)),
            ListChange::Remove(reference) => ListMutation::remove_where(names_bookmark(reference)),
        }
    }
    fn cell() -> &'static ListSyncCell<String> {
        &SYNC
    }
}

/// Add event to bookmarks
///
/// # Arguments
/// * `event_id` - The event ID to bookmark, or a `kind:pubkey:d` coordinate
pub async fn bookmark_event(event_id: String) -> Result<(), String> {
    let event_id = parse_bookmark_reference(&event_id)?;
    if is_bookmarked(&event_id) {
        return Ok(());
    }
    ListSync::apply(ListChange::Add(event_id)).await
}
/// Remove event from bookmarks
///
/// # Arguments
/// * `event_id` - The bookmarked event ID or `kind:pubkey:d` coordinate
pub async fn unbookmark_event(event_id: String) -> Result<(), String> {
    let event_id = parse_bookmark_reference(&event_id)?;
    ListSync::apply(ListChange::Remove(event_id)).await
}

/// Undo, in the signal, every change whose publish failed (they were undone
/// as they failed) and clear the failure.
#[allow(dead_code)]
pub fn rollback_bookmarks() {
    ListSync::rollback()
}

/// Retry the changes whose publish failed, in order. Each is applied
/// optimistically again and undone again if it still fails; the changes
/// after a failing one stay queued for the next retry.
#[allow(dead_code)]
pub async fn retry_bookmark_publish() {
    ListSync::retry().await
}

/// Dismiss the failure: the failed changes stay undone and are forgotten.
#[allow(dead_code)]
pub fn dismiss_bookmark_error() {
    ListSync::dismiss()
}

/// Reset the in-memory list for the logout registry
/// (`stores::account_reset`): the list, the sync status and the failed
/// changes — a change that failed for the account being logged out must not
/// be retried, and so published, under the next account's key. The
/// kind-10003 event on the relays is untouched; the next login reloads it.
pub fn reset_bookmarks() {
    *BOOKMARKED_EVENTS.peek().data().write() = Vec::new();
    ListSync::dismiss()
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
    use crate::stores::replaceable_publish::preview_mutation;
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

    /// What reaches the wire: the change, on the whole list — a relay hint
    /// on a kept entry, a tag this client does not read, and every other
    /// entry stay. The list's first entry creates the event.
    #[test]
    fn a_change_reaches_the_wire_as_a_delta_on_the_whole_list() {
        let (note, other) = (id(1), id(2));
        let base = list_event(&[
            tag(&["alt", "Bookmarks"]),
            tag(&["e", &note, "wss://relay.example"]),
            tag(&["x", "not-read-by-this-client"]),
        ]);
        let added = preview_mutation(
            Some(&base),
            &BookmarkList::mutation(&ListChange::Add(other.clone())),
            None,
        );
        assert_eq!(
            added,
            vec![
                tag(&["alt", "Bookmarks"]),
                tag(&["e", &note, "wss://relay.example"]),
                tag(&["x", "not-read-by-this-client"]),
                tag(&["e", &other]),
            ]
        );
        let removed = preview_mutation(
            Some(&base),
            &BookmarkList::mutation(&ListChange::Remove(note.clone())),
            None,
        );
        assert_eq!(
            removed,
            vec![tag(&["alt", "Bookmarks"]), tag(&["x", "not-read-by-this-client"])]
        );
        let first = preview_mutation(
            None,
            &BookmarkList::mutation(&ListChange::Add(ARTICLE.to_string())),
            None,
        );
        assert_eq!(first, vec![tag(&["a", ARTICLE])]);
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
