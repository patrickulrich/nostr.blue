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
use nostrblue_protocol::CompactSortExt;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::replaceable_publish::{
    ListChange, ListMutation, ListSyncCell, OptimisticList, OptimisticListSync,
};
use crate::stores::{auth_store, nostr_client};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use dioxus_stores::{GlobalStore, Store};
use nostr::nips::nip01::Coordinate;
use nostr_sdk::prelude::{Event, EventId, Filter, Kind, PublicKey, Tag, Tags};
use std::collections::HashSet;
use std::future::Future;

/// Store for bookmarked references with fine-grained reactivity
#[derive(Clone, Debug, Default, Store)]
pub struct BookmarkedEventsStore {
    /// Event IDs (hex) and `kind:pubkey:d` coordinates, as written on the wire.
    pub data: Vec<String>,
}
/// Global store to track bookmarked references in list order.
pub static BOOKMARKED_EVENTS: GlobalStore<BookmarkedEventsStore> =
    Global::new(BookmarkedEventsStore::default);
/// O(1) per-key reactive bookmark lookup table synced with [`BOOKMARKED_EVENTS`].
/// Subscribing to `is_bookmarked(id)` only dirties that specific event's card.
pub static BOOKMARKED_SET: GlobalEntityStore<String, bool> =
    Global::new(|| EntityMap::new(4_096));
/// O(1) per-key reactive lookup table for NIP-51 private (NIP-44 encrypted)
/// bookmarks stored inside kind-10003 `event.content`.
pub static BOOKMARKED_PRIVATE_SET: GlobalEntityStore<String, bool> =
    Global::new(|| EntityMap::new(4_096));

fn set_bookmarks_list(bookmarks: Vec<String>) {
    let prev = BOOKMARKED_EVENTS.resolve().data().peek().clone();
    *BOOKMARKED_EVENTS.resolve().data().write() = bookmarks.clone();
    let set_store = BOOKMARKED_SET.resolve();
    let next_set: HashSet<&str> = bookmarks.iter().map(String::as_str).collect();
    for old_id in &prev {
        if !next_set.contains(old_id.as_str()) {
            set_store.remove_entry(old_id.as_str());
        }
    }
    for id in bookmarks {
        set_store.insert_entry(id, true);
    }
}

fn set_private_bookmarks_set(private_refs: &[String]) {
    let priv_store = BOOKMARKED_PRIVATE_SET.resolve();
    let prev: HashSet<String> = priv_store.snapshot_entries().into_keys().collect();
    let next_set: HashSet<&str> = private_refs.iter().map(String::as_str).collect();
    for old_id in &prev {
        if !next_set.contains(old_id.as_str()) {
            priv_store.remove_entry(old_id.as_str());
        }
    }
    for id in private_refs {
        priv_store.insert_entry(id.clone(), true);
    }
}

fn merge_bookmark_lists(public: Vec<String>, private: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut merged = Vec::with_capacity(public.len() + private.len());
    for item in public.into_iter().chain(private) {
        if seen.insert(item.clone()) {
            merged.push(item);
        }
    }
    merged
}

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

/// Initialize bookmarks by fetching from relays (reading both public NIP-51
/// tags and NIP-44 encrypted private tags inside kind-10003 `content`).
pub async fn init_bookmarks() -> Result<(), String> {
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    log::info!("Loading bookmarks for {}", pubkey_str);
    let filter = Filter::new().author(pubkey).kind(Kind::Bookmarks).limit(1);
    match nostr_client::fetch(filter, nostr_client::FetchProfile::Std).await {
        Ok(events) => {
            // A replaceable event: when relays disagree, the newest version wins.
            if let Some(event) = events.into_iter().max_by_key(|event| event.created_at) {
                let public = bookmark_refs_from_tags(&event.tags);
                let (private, private_count) = if !event.content.trim().is_empty() {
                    match crate::utils::list_encryption::decrypt_private_tags(&event).await {
                        Ok(tags) => {
                            let refs = bookmark_refs_from_tag_slice(&tags);
                            let count = refs.len();
                            (refs, Some(count))
                        }
                        Err(e) => {
                            log::warn!("Could not decrypt private bookmarks: {}", e);
                            (Vec::new(), None)
                        }
                    }
                } else {
                    (Vec::new(), Some(0))
                };
                crate::stores::list_backup_guard::observe_inbound_event(&event, private_count);
                set_private_bookmarks_set(&private);
                let merged = merge_bookmark_lists(public, private);
                log::info!("Loaded {} bookmarks", merged.len());
                set_bookmarks_list(merged);
            } else {
                set_private_bookmarks_set(&[]);
                set_bookmarks_list(Vec::new());
            }
            Ok(())
        }
        Err(e) => {
            log::error!("Failed to fetch bookmarks: {}", e);
            Err(format!("Failed to fetch bookmarks: {}", e))
        }
    }
}

/// Extract bookmark references (`e` and `a` tags) from a slice of decrypted tags.
fn bookmark_refs_from_tag_slice(tags: &[Tag]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut references = Vec::new();
    for tag in tags {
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

/// Check if an event is bookmarked (O(1) per-key reactive lookup — subscribes
/// the calling component ONLY to this `event_id`'s bookmark status).
pub fn is_bookmarked(event_id: &str) -> bool {
    BOOKMARKED_SET
        .resolve()
        .get_tracked(event_id)
        .unwrap_or(false)
}

/// Check if an event is stored as a NIP-51 private (encrypted) bookmark.
pub fn is_privately_bookmarked(event_id: &str) -> bool {
    BOOKMARKED_PRIVATE_SET
        .resolve()
        .get_tracked(event_id)
        .unwrap_or(false)
}

/// Untracked check for private bookmark membership.
pub fn is_privately_bookmarked_peek(event_id: &str) -> bool {
    BOOKMARKED_PRIVATE_SET
        .resolve()
        .peek_entry(event_id)
        .unwrap_or(false)
}

/// Return all bookmarked NIP-52 calendar event coordinates (`31922:*` / `31923:*`),
/// reactive to changes in [`BOOKMARKED_EVENTS`].
pub fn get_bookmarked_calendar_event_coords() -> Vec<String> {
    BOOKMARKED_EVENTS
        .resolve()
        .data()
        .read()
        .iter()
        .filter(|r| r.starts_with("31922:") || r.starts_with("31923:"))
        .cloned()
        .collect()
}

/// Untracked check for non-reactive async/store paths (e.g. click handlers and
/// optimistic list mutations).
pub fn is_bookmarked_peek(event_id: &str) -> bool {
    BOOKMARKED_SET
        .resolve()
        .peek_entry(event_id)
        .unwrap_or(false)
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
        BOOKMARKED_EVENTS.resolve().data().peek().clone()
    }
    fn write(bookmarks: Vec<String>) {
        set_bookmarks_list(bookmarks);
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

/// Add event to public bookmarks (`kind 10003` cleartext tag).
///
/// # Arguments
/// * `event_id` - The event ID to bookmark, or a `kind:pubkey:d` coordinate
pub async fn bookmark_event(event_id: String) -> Result<(), String> {
    let event_id = parse_bookmark_reference(&event_id)?;
    if is_bookmarked_peek(&event_id) {
        if is_privately_bookmarked_peek(&event_id) {
            return move_bookmark_visibility(event_id, false).await;
        }
        return Ok(());
    }
    ListSync::apply(ListChange::Add(event_id)).await
}

/// Add event to private NIP-51 bookmarks (`kind 10003` NIP-44 encrypted `.content`).
///
/// Interoperable with any NIP-51 client supporting encrypted bookmarks while
/// keeping attendance/reading interest completely private.
pub async fn bookmark_event_private(event_id: String) -> Result<(), String> {
    let reference = parse_bookmark_reference(&event_id)?;
    if is_privately_bookmarked_peek(&reference) {
        return Ok(());
    }
    // If already publicly bookmarked, atomically move the tag from public -> private
    // so we never leave the tag cleartext on relays while claiming it is private.
    if is_bookmarked_peek(&reference) {
        return move_bookmark_visibility(reference, true).await;
    }
    // Optimistically update local stores.
    {
        let mut next = BOOKMARKED_EVENTS.resolve().data().peek().clone();
        if !next.contains(&reference) {
            next.push(reference.clone());
            set_bookmarks_list(next);
        }
    }
    BOOKMARKED_PRIVATE_SET
        .resolve()
        .insert_entry(reference.clone(), true);

    let mutation = ListMutation::add_tag_unless(bookmark_tag(&reference), names_bookmark(&reference));
    match crate::stores::replaceable_publish::publish_verified_private_list_mutation(
        Kind::Bookmarks,
        None,
        mutation,
        QueueEventType::Bookmark,
    )
    .await
    {
        Ok(_) => Ok(()),
        Err(e) => {
            // Delta rollback: only revert this reference so concurrent mutations survive.
            BOOKMARKED_PRIVATE_SET
                .resolve()
                .remove_entry(reference.as_str());
            let mut cur = BOOKMARKED_EVENTS.resolve().data().peek().clone();
            cur.retain(|r| r != &reference);
            set_bookmarks_list(cur);
            Err(e.to_string())
        }
    }
}

/// Remove event from bookmarks (clears BOTH public tags and private encrypted tags
/// in one atomic verified replaceable publish).
///
/// # Arguments
/// * `event_id` - The bookmarked event ID or `kind:pubkey:d` coordinate
pub async fn unbookmark_event(event_id: String) -> Result<(), String> {
    let reference = parse_bookmark_reference(&event_id)?;
    let was_bookmarked = is_bookmarked_peek(&reference);
    let was_private = is_privately_bookmarked_peek(&reference);

    {
        let mut next = BOOKMARKED_EVENTS.resolve().data().peek().clone();
        next.retain(|r| r != &reference);
        set_bookmarks_list(next);
    }
    if was_private {
        BOOKMARKED_PRIVATE_SET
            .resolve()
            .remove_entry(reference.as_str());
    }

    let mutation = ListMutation::remove_where(names_bookmark(&reference));
    match crate::stores::replaceable_publish::publish_verified_private_list_mutation(
        Kind::Bookmarks,
        None,
        mutation,
        QueueEventType::Bookmark,
    )
    .await
    {
        Ok(_) => Ok(()),
        Err(e) => {
            // Delta rollback: re-insert only this reference without clobbering concurrent changes.
            if was_bookmarked {
                let mut cur = BOOKMARKED_EVENTS.resolve().data().peek().clone();
                if !cur.contains(&reference) {
                    cur.push(reference.clone());
                    set_bookmarks_list(cur);
                }
            }
            if was_private {
                BOOKMARKED_PRIVATE_SET
                    .resolve()
                    .insert_entry(reference, true);
            }
            Err(e.to_string())
        }
    }
}

/// Atomically move a bookmark between Public (cleartext `tags`) and Private
/// (NIP-44 encrypted `.content`) inside `kind 10003` in a single publish,
/// preserving any relay hints on the existing tag.
pub async fn move_bookmark_visibility(
    event_id: String,
    to_private: bool,
) -> Result<(), String> {
    let reference = parse_bookmark_reference(&event_id)?;
    let was_private = is_privately_bookmarked_peek(&reference);
    let was_bookmarked = is_bookmarked_peek(&reference);
    if was_bookmarked && was_private == to_private {
        return Ok(());
    }
    if !was_bookmarked {
        let mut next = BOOKMARKED_EVENTS.resolve().data().peek().clone();
        if !next.contains(&reference) {
            next.push(reference.clone());
            set_bookmarks_list(next);
        }
    }
    if to_private {
        BOOKMARKED_PRIVATE_SET
            .resolve()
            .insert_entry(reference.clone(), true);
    } else {
        BOOKMARKED_PRIVATE_SET
            .resolve()
            .remove_entry(reference.as_str());
    }

    let fallback = bookmark_tag(&reference);
    match crate::stores::replaceable_publish::publish_verified_move_list_entry(
        Kind::Bookmarks,
        None,
        names_bookmark(&reference),
        fallback,
        to_private,
        QueueEventType::Bookmark,
    )
    .await
    {
        Ok(_) => Ok(()),
        Err(e) => {
            // Delta rollback: undo only this reference's change.
            if !was_bookmarked {
                let mut cur = BOOKMARKED_EVENTS.resolve().data().peek().clone();
                cur.retain(|r| r != &reference);
                set_bookmarks_list(cur);
            }
            if was_private {
                BOOKMARKED_PRIVATE_SET
                    .resolve()
                    .insert_entry(reference, true);
            } else {
                BOOKMARKED_PRIVATE_SET
                    .resolve()
                    .remove_entry(reference.as_str());
            }
            Err(e.to_string())
        }
    }
}

/// Batch-remove unresolved / deleted bookmark references from BOTH public and
/// private buckets of `kind 10003` in a single verified publish.
pub async fn cleanup_missing_bookmarks(refs: Vec<String>) -> Result<usize, String> {
    let valid_refs: HashSet<String> = refs
        .into_iter()
        .filter_map(|r| parse_bookmark_reference(&r).ok())
        .collect();
    if valid_refs.is_empty() {
        return Ok(0);
    }
    let current_list = BOOKMARKED_EVENTS.resolve().data().peek().clone();
    let removed_refs: Vec<String> = current_list
        .iter()
        .filter(|r| valid_refs.contains(r.as_str()))
        .cloned()
        .collect();
    let removed_private: Vec<String> = removed_refs
        .iter()
        .filter(|r| is_privately_bookmarked_peek(r))
        .cloned()
        .collect();
    let removed_count = removed_refs.len();
    let next_list: Vec<String> = current_list
        .into_iter()
        .filter(|r| !valid_refs.contains(r.as_str()))
        .collect();
    set_bookmarks_list(next_list);
    for r in &removed_private {
        BOOKMARKED_PRIVATE_SET.resolve().remove_entry(r.as_str());
    }

    let targets = valid_refs.clone();
    let mutation = ListMutation::remove_where(move |tag| {
        matches!(tag.kind(), "e" | "a")
            && tag.content().is_some_and(|c| targets.contains(c))
    });
    match crate::stores::replaceable_publish::publish_verified_private_list_mutation(
        Kind::Bookmarks,
        None,
        mutation,
        QueueEventType::Bookmark,
    )
    .await
    {
        Ok(_) => Ok(removed_count),
        Err(e) => {
            // Delta rollback: restore only the removed items without overwriting concurrent changes.
            if !removed_refs.is_empty() {
                let mut cur = BOOKMARKED_EVENTS.resolve().data().peek().clone();
                let existing: HashSet<String> = cur.iter().cloned().collect();
                for r in &removed_refs {
                    if !existing.contains(r) {
                        cur.push(r.clone());
                    }
                }
                set_bookmarks_list(cur);
            }
            for r in removed_private {
                BOOKMARKED_PRIVATE_SET.resolve().insert_entry(r, true);
            }
            Err(e.to_string())
        }
    }
}

/// Reset the in-memory list for the logout registry
/// (`stores::account_reset`): the list, the sync status and the failed
/// changes — a change that failed for the account being logged out must not
/// be retried, and so published, under the next account's key. The
/// kind-10003 event on the relays is untouched; the next login reloads it.
pub fn reset_bookmarks() {
    *BOOKMARKED_EVENTS.resolve().data().write() = Vec::new();
    BOOKMARKED_SET.resolve().clear_entries();
    BOOKMARKED_PRIVATE_SET.resolve().clear_entries();
    ListSync::dismiss()
}
/// Visibility filter for `kind 10003` bookmarks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BookmarkVisibilityFilter {
    #[default]
    All,
    Public,
    Private,
}

/// Paginated page of resolved bookmarks + any references that failed to resolve
/// on relays/DB, with pre-filter cursor advancement so missing events never stall
/// pagination.
#[derive(Clone, Debug, Default)]
pub struct BookmarkPageResult {
    pub events: Vec<(String, Event)>,
    pub missing_refs: Vec<String>,
    pub next_cursor: usize,
    pub has_more: bool,
}

/// Return the current bookmark references filtered by visibility, ordered
/// most-recently-bookmarked first.
pub fn filtered_bookmark_refs(filter: BookmarkVisibilityFilter) -> Vec<String> {
    let all: Vec<String> = BOOKMARKED_EVENTS.resolve().data().peek().clone();
    all.into_iter()
        .rev()
        .filter(|r| match filter {
            BookmarkVisibilityFilter::All => true,
            BookmarkVisibilityFilter::Public => !is_privately_bookmarked_peek(r),
            BookmarkVisibilityFilter::Private => is_privately_bookmarked_peek(r),
        })
        .collect()
}

/// Compute `(total, public_count, private_count)` reactively for `kind 10003`.
pub fn bookmark_visibility_counts_tracked() -> (usize, usize, usize) {
    let data = BOOKMARKED_EVENTS.resolve().data();
    let all = data.read();
    let total = all.len();
    let mut private = 0usize;
    for r in all.iter() {
        if is_privately_bookmarked(r) {
            private += 1;
        }
    }
    (total, total.saturating_sub(private), private)
}

/// Batch-hydrate an ordered list of NIP-51 references (`e` hex event IDs and
/// `a` `kind:pubkey:d` coordinates) from DB + relays.
///
/// Returns `(resolved_pairs, missing_refs)` in the caller's requested order,
/// deduplicated by reference.
pub async fn fetch_events_for_references(
    refs: &[String],
) -> Result<(Vec<(String, Event)>, Vec<String>), String> {
    if refs.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut event_ids: Vec<EventId> = Vec::new();
    let mut coords: Vec<Coordinate> = Vec::new();
    for raw in refs {
        if let Ok(event_id) = EventId::from_hex(raw) {
            event_ids.push(event_id);
        } else if let Ok(coord) = Coordinate::from_kpi_format(raw) {
            coords.push(coord);
        }
    }
    let mut filters: Vec<Filter> = Vec::new();
    if !event_ids.is_empty() {
        filters.push(Filter::new().ids(event_ids));
    }
    for coord in coords {
        filters.push(
            Filter::new()
                .kind(coord.kind)
                .author(coord.public_key)
                .identifier(coord.identifier)
                .limit(1),
        );
    }
    if filters.is_empty() {
        return Ok((Vec::new(), refs.to_vec()));
    }
    // Chunk filters to <= 10 per REQ so relays with strict per-REQ filter caps don't reject the batch.
    const MAX_FILTERS_PER_REQ: usize = 10;
    let mut fetched: Vec<Event> = Vec::new();
    let mut last_err: Option<String> = None;
    let mut any_ok = false;
    for chunk in filters.chunks(MAX_FILTERS_PER_REQ) {
        match nostr_client::fetch(chunk.to_vec(), nostr_client::FetchProfile::Slow).await {
            Ok(events) => {
                any_ok = true;
                fetched.extend(events);
            }
            Err(e) => {
                log::warn!("Bookmark batch fetch chunk failed: {}", e);
                last_err = Some(e.to_string());
            }
        }
    }
    if !any_ok && let Some(e) = last_err {
        return Err(format!("Failed to fetch bookmarked events: {}", e));
    }

    let mut by_id: std::collections::HashMap<String, Event> = std::collections::HashMap::new();
    let mut by_coord: std::collections::HashMap<String, Event> = std::collections::HashMap::new();
    for ev in fetched {
        if let Some(coord) = ev.coordinate() {
            let key = coord.to_string();
            let replace = by_coord
                .get(&key)
                .map(|existing| ev.created_at > existing.created_at)
                .unwrap_or(true);
            if replace {
                by_coord.insert(key, ev.clone());
            }
        }
        by_id.insert(ev.id.to_hex(), ev);
    }

    let mut resolved = Vec::new();
    let mut missing = Vec::new();
    let mut seen_refs = HashSet::new();
    for raw in refs {
        if !seen_refs.insert(raw.as_str()) {
            continue;
        }
        if let Some(ev) = by_id.get(raw).or_else(|| by_coord.get(raw)) {
            resolved.push((raw.clone(), ev.clone()));
        } else {
            missing.push(raw.clone());
        }
    }
    Ok((resolved, missing))
}

/// Pure cursor slice calculation for bookmark pagination (unit-tested so
/// missing/unresolvable events never stall the cursor).
pub(crate) fn slice_bookmark_page(
    refs: &[String],
    cursor: usize,
    limit: usize,
) -> (&[String], usize, bool) {
    if cursor >= refs.len() || limit == 0 {
        return (&[], refs.len(), false);
    }
    let end = (cursor + limit).min(refs.len());
    (&refs[cursor..end], end, end < refs.len())
}

/// Fetch one page of bookmarked events using pre-filter cursor advancement.
pub async fn fetch_bookmarked_events_page(
    cursor: usize,
    limit: usize,
    visibility: BookmarkVisibilityFilter,
) -> Result<BookmarkPageResult, String> {
    let all_refs = filtered_bookmark_refs(visibility);
    let (slice, next_cursor, has_more) = slice_bookmark_page(&all_refs, cursor, limit);
    if slice.is_empty() {
        return Ok(BookmarkPageResult {
            events: Vec::new(),
            missing_refs: Vec::new(),
            next_cursor,
            has_more: false,
        });
    }
    let (events, missing_refs) = fetch_events_for_references(slice).await?;
    Ok(BookmarkPageResult {
        events,
        missing_refs,
        next_cursor,
        has_more,
    })
}

/// NIP-51 Bookmark Set (`kind 30003`) summary for the Collections tab.
#[derive(Clone, Debug, PartialEq)]
pub struct BookmarkSetSummary {
    pub d_tag: String,
    pub title: String,
    pub description: Option<String>,
    pub image: Option<String>,
    pub pubkey: String,
    pub naddr: String,
    pub coordinate: String,
    pub public_refs: Vec<String>,
    pub private_refs: Vec<String>,
    pub created_at: u64,
    pub event: Event,
}

impl BookmarkSetSummary {
    pub fn total_count(&self) -> usize {
        let mut seen: HashSet<&str> = self.public_refs.iter().map(String::as_str).collect();
        seen.extend(self.private_refs.iter().map(String::as_str));
        seen.len()
    }
}

/// Parse a `kind 30003` (`Kind::BookmarkSet`) event + optional decrypted private
/// tags into a [`BookmarkSetSummary`].
pub fn parse_bookmark_set_summary(
    event: &Event,
    private_tags: &[Tag],
) -> Option<BookmarkSetSummary> {
    if event.kind != Kind::BookmarkSet {
        return None;
    }
    let d_tag = event.tags.identifier()?.trim().to_string();
    if d_tag.is_empty() {
        return None;
    }
    let pubkey = event.pubkey.to_hex();
    let title = crate::utils::event::tag_value(event, "title")
        .or_else(|| crate::utils::event::tag_value(event, "name"))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| d_tag.clone());
    let description = crate::utils::event::tag_value(event, "description")
        .filter(|s| !s.trim().is_empty());
    let image = crate::utils::event::tag_value(event, "image")
        .filter(|s| crate::utils::validation::is_valid_http_url(s));
    let coordinate = format!("{}:{}:{}", Kind::BookmarkSet.as_u16(), pubkey, d_tag);
    let naddr = crate::utils::event::build_naddr(Kind::BookmarkSet.as_u16(), &pubkey, &d_tag)
        .unwrap_or_else(|| coordinate.clone());
    let public_refs = bookmark_refs_from_tags(&event.tags);
    let private_refs = bookmark_refs_from_tag_slice(private_tags);
    Some(BookmarkSetSummary {
        d_tag,
        title,
        description,
        image,
        pubkey,
        naddr,
        coordinate,
        public_refs,
        private_refs,
        created_at: event.created_at.as_secs(),
        event: event.clone(),
    })
}

/// Fetch the current user's NIP-51 Bookmark Sets (`kind 30003`), newest version
/// per `d`-tag, decrypting any NIP-44 private items.
pub async fn fetch_user_bookmark_sets() -> Result<Vec<BookmarkSetSummary>, String> {
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::BookmarkSet)
        .limit(100);
    let events = nostr_client::fetch(filter, nostr_client::FetchProfile::Std)
        .await
        .map_err(|e| format!("Failed to fetch bookmark collections: {}", e))?;

    let mut newest_by_d: std::collections::HashMap<String, Event> = std::collections::HashMap::new();
    for ev in events {
        let Some(d) = ev.tags.identifier().map(|s| s.to_string()) else {
            continue;
        };
        if d.trim().is_empty() {
            continue;
        }
        let replace = newest_by_d
            .get(&d)
            .map(|existing| ev.created_at > existing.created_at)
            .unwrap_or(true);
        if replace {
            newest_by_d.insert(d, ev);
        }
    }

    let mut sets = Vec::with_capacity(newest_by_d.len());
    for (_, ev) in newest_by_d {
        let private_tags = if !ev.content.trim().is_empty() {
            crate::utils::list_encryption::decrypt_private_tags(&ev)
                .await
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        if let Some(summary) = parse_bookmark_set_summary(&ev, &private_tags) {
            sets.push(summary);
        }
    }
    sets.sort_compact_by_key(|s| std::cmp::Reverse(s.created_at));
    Ok(sets)
}

/// Create or update metadata (`title`, `description`, `image`) on a NIP-51
/// `kind 30003` Bookmark Set without disturbing existing public or private items.
pub async fn create_or_update_bookmark_set(
    d_tag: String,
    title: String,
    description: Option<String>,
    image: Option<String>,
) -> Result<String, String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("Sign in required to save a collection".to_string());
    }
    let clean_d = d_tag.trim().to_string();
    let clean_title = title.trim().to_string();
    if clean_d.is_empty() || clean_title.is_empty() {
        return Err("Collection title is required".to_string());
    }
    let mut public_mutation = ListMutation::remove_where(|tag| {
        matches!(tag.kind(), "title" | "description" | "image")
    })
    .and_add_tag_unless(Tag::custom("title", [clean_title]), |t| t.kind() == "title");
    if let Some(desc) = description.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        public_mutation = public_mutation
            .and_add_tag_unless(Tag::custom("description", [desc]), |t| t.kind() == "description");
    }
    if let Some(img) = image
        .map(|s| s.trim().to_string())
        .filter(|s| crate::utils::validation::is_valid_http_url(s))
    {
        public_mutation = public_mutation
            .and_add_tag_unless(Tag::custom("image", [img]), |t| t.kind() == "image");
    }
    let published = crate::stores::replaceable_publish::publish_verified_dual_list_mutation(
        Kind::BookmarkSet,
        Some(clean_d),
        public_mutation,
        ListMutation::default(),
        QueueEventType::Bookmark,
    )
    .await
    .map_err(|e| e.to_string())?;
    Ok(published.event_id.to_hex())
}

/// Add a reference (`e` event ID or `a` coordinate) to a `kind 30003` Bookmark Set.
pub async fn add_ref_to_bookmark_set(
    d_tag: &str,
    reference: &str,
    private: bool,
) -> Result<(), String> {
    let reference = parse_bookmark_reference(reference)?;
    let tag = bookmark_tag(&reference);
    let (pub_mut, priv_mut) = if private {
        (
            ListMutation::default(),
            ListMutation::add_tag_unless(tag, names_bookmark(&reference)),
        )
    } else {
        (
            ListMutation::add_tag_unless(tag, names_bookmark(&reference)),
            ListMutation::default(),
        )
    };
    crate::stores::replaceable_publish::publish_verified_dual_list_mutation(
        Kind::BookmarkSet,
        Some(d_tag.to_string()),
        pub_mut,
        priv_mut,
        QueueEventType::Bookmark,
    )
    .await
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// Remove a reference from BOTH public and private buckets of a `kind 30003`
/// Bookmark Set in one atomic verified publish.
pub async fn remove_ref_from_bookmark_set(d_tag: &str, reference: &str) -> Result<(), String> {
    let reference = parse_bookmark_reference(reference)?;
    let mutation = ListMutation::remove_where(names_bookmark(&reference));
    crate::stores::replaceable_publish::publish_verified_private_list_mutation(
        Kind::BookmarkSet,
        Some(d_tag.to_string()),
        mutation,
        QueueEventType::Bookmark,
    )
    .await
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// Request deletion (NIP-09) of a user's `kind 30003` Bookmark Set.
pub async fn delete_bookmark_set(event: &Event) -> Result<(), String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("Sign in required to delete a collection".to_string());
    }
    use nostr::nips::nip09::EventDeletionRequest;
    use nostr::prelude::IntoEventBuilder;
    let mut request = EventDeletionRequest::new().id(event.id);
    if let Some(coord) = event.coordinate() {
        request = request.coordinate(coord.to_owned());
    }
    let builder = request
        .into_event_builder()
        .tag(Tag::custom("k", [Kind::BookmarkSet.as_u16().to_string()]));
    let signed = crate::stores::publish_queue::enqueue_builder(
        builder,
        QueueEventType::Other("delete".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to delete collection: {}", e))?;
    crate::stores::event_cache::ingest_event(&signed);
    Ok(())
}

/// Get the total number of bookmarks
#[cfg(any(test, feature = "test-support"))]
pub fn get_bookmarks_count() -> usize {
    BOOKMARKED_EVENTS.resolve().data().peek().len()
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

    #[test]
    fn unbookmark_and_move_handle_both_buckets_and_preserve_relay_hints() {
        use crate::stores::replaceable_publish::{
            apply_move_list_entry, apply_private_list_mutation,
        };
        let (note, other) = (id(1), id(2));
        let public = vec![
            tag(&["e", &note, "wss://relay.example"]),
            tag(&["e", &other]),
        ];
        let private = vec![tag(&["e", &note, "wss://priv.example"]), tag(&["a", ARTICLE])];

        // Dual-bucket removal clears `note` from BOTH public and private tags in one pass.
        let remove = ListMutation::remove_where(names_bookmark(&note));
        let (pub_after, priv_after, changed) =
            apply_private_list_mutation(&public, &private, &remove, None, true);
        assert!(changed);
        assert_eq!(pub_after, vec![tag(&["e", &other])]);
        assert_eq!(priv_after, vec![tag(&["a", ARTICLE])]);

        // Atomic move Public -> Private keeps the existing relay hint verbatim.
        let (pub_moved, priv_moved, moved) = apply_move_list_entry(
            &[tag(&["e", &note, "wss://relay.example"]), tag(&["e", &other])],
            &[tag(&["a", ARTICLE])],
            names_bookmark(&note),
            &bookmark_tag(&note),
            true,
            None,
            true,
        );
        assert!(moved);
        assert_eq!(pub_moved, vec![tag(&["e", &other])]);
        assert_eq!(
            priv_moved,
            vec![
                tag(&["a", ARTICLE]),
                tag(&["e", &note, "wss://relay.example"]),
            ]
        );

        // Atomic move Private -> Public moves it back with relay hint intact.
        let (pub_back, priv_back, moved_back) = apply_move_list_entry(
            &pub_moved,
            &priv_moved,
            names_bookmark(&note),
            &bookmark_tag(&note),
            false,
            None,
            true,
        );
        assert!(moved_back);
        assert_eq!(
            pub_back,
            vec![
                tag(&["e", &other]),
                tag(&["e", &note, "wss://relay.example"]),
            ]
        );
        assert_eq!(priv_back, vec![tag(&["a", ARTICLE])]);
    }

    #[test]
    fn slice_bookmark_page_advances_cursor_by_requested_slice() {
        let refs = vec![id(1), id(2), id(3), id(4), id(5)];
        let (s1, next1, more1) = slice_bookmark_page(&refs, 0, 2);
        assert_eq!(s1.len(), 2);
        assert_eq!(next1, 2);
        assert!(more1);

        let (s2, next2, more2) = slice_bookmark_page(&refs, next1, 2);
        assert_eq!(s2.len(), 2);
        assert_eq!(next2, 4);
        assert!(more2);

        let (s3, next3, more3) = slice_bookmark_page(&refs, next2, 2);
        assert_eq!(s3.len(), 1);
        assert_eq!(next3, 5);
        assert!(!more3);
    }

    #[test]
    fn parse_bookmark_set_summary_reads_metadata_public_and_private_items() {
        let keys = Keys::generate();
        let ev = EventBuilder::new(Kind::BookmarkSet, "")
            .tags(vec![
                Tag::identifier("rust-reads"),
                Tag::custom("title", ["Rust Reads"]),
                Tag::custom("description", ["Favorite articles"]),
                tag(&["a", ARTICLE]),
            ])
            .finalize(&keys)
            .unwrap();
        let priv_tags = vec![tag(&["e", &id(7)])];
        let summary = parse_bookmark_set_summary(&ev, &priv_tags).unwrap();
        assert_eq!(summary.d_tag, "rust-reads");
        assert_eq!(summary.title, "Rust Reads");
        assert_eq!(summary.description.as_deref(), Some("Favorite articles"));
        assert_eq!(summary.public_refs, vec![ARTICLE.to_string()]);
        assert_eq!(summary.private_refs, vec![id(7)]);
        assert_eq!(summary.total_count(), 2);
    }
}
