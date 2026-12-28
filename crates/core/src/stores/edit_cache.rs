use nostrblue_protocol::CompactSortExt;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use nostr::event::Event as NostrEvent;
use std::collections::{HashMap, VecDeque};
use std::sync::{LazyLock, Mutex, OnceLock};

use super::nostr_client::edits::KIND_NOTE_EDIT;

/// Cap on cached originals. The cache is a session accelerator — edits are
/// re-derived from the events a session processes — so a long scrolling
/// session must not grow it without bound. Eviction is first-in/first-out.
pub const MAX_CACHED_EDITS: usize = 500;

/// Cap on the history kept for one original. Each entry carries the full
/// edited content, so an author spamming kind-1010 edits of a single note
/// must not grow one entry without bound; the newest edits are kept.
pub const MAX_HISTORY_PER_NOTE: usize = 100;

#[derive(Clone, Debug, PartialEq)]
pub struct EditInfo {
    pub edited_content: String,
    pub edited_at: u64,
    pub edit_event_id: String,
    pub edit_count: usize,
    /// Full tag list from the winning `kind:1010` edit event so `:emoji:`,
    /// `imeta`, and `q` tags added in an edit render alongside the edited body.
    pub edited_tags: std::sync::Arc<Vec<Tag>>,
}

/// Deterministic NIP-01 recency ordering for competing `kind:1010` edits:
/// higher `created_at` wins; on equal `created_at`, lexicographically smaller
/// `event_id` wins.
fn edit_is_newer(
    candidate_ts: u64,
    candidate_id_hex: &str,
    existing_ts: u64,
    existing_id_hex: &str,
) -> bool {
    candidate_ts > existing_ts
        || (candidate_ts == existing_ts && candidate_id_hex < existing_id_hex)
}

#[derive(Clone, Debug)]
pub struct EditHistoryEntry {
    pub content: String,
    pub timestamp: u64,
    pub event_id: String,
}

struct EditCacheInner {
    edits: HashMap<String, EditInfo>,
    /// Insertion order of `edits` keys, for first-in/first-out eviction at
    /// [`MAX_CACHED_EDITS`]. A key is appended only when it first enters the
    /// map; refreshing an existing entry keeps its place.
    order: VecDeque<String>,
}

static EDIT_CACHE: OnceLock<Mutex<EditCacheInner>> = OnceLock::new();

fn get_cache() -> &'static Mutex<EditCacheInner> {
    EDIT_CACHE.get_or_init(|| {
        Mutex::new(EditCacheInner {
            edits: HashMap::new(),
            order: VecDeque::new(),
        })
    })
}

/// Insert `info` for `key`, evicting the oldest entries once the map holds
/// [`MAX_CACHED_EDITS`] originals (also keeping `EDIT_HISTORY` bounded in lockstep).
fn insert_edit(cache: &mut EditCacheInner, key: String, info: EditInfo) {
    let mut evicted_keys: Vec<String> = Vec::new();
    if cache.edits.insert(key.clone(), info).is_none() {
        cache.order.push_back(key);
        while cache.order.len() > MAX_CACHED_EDITS {
            if let Some(evicted) = cache.order.pop_front() {
                cache.edits.remove(&evicted);
                evicted_keys.push(evicted);
            }
        }
    }
    if !evicted_keys.is_empty()
        && let Ok(mut history) = EDIT_HISTORY.lock()
    {
        for evicted in evicted_keys {
            history.remove(&evicted);
        }
    }
}

pub static EDIT_VERSION: GlobalSignal<u64> = Signal::global(|| 0);

/// O(1) per-note reactive edit registry backed by `SelectorScope::hash_child_unmapped`.
pub static EDIT_REGISTRY: crate::stores::entity_store::GlobalEntityStore<String, EditInfo> =
    Global::new(|| crate::stores::entity_store::EntityMap::new(MAX_CACHED_EDITS));

pub static EDIT_HISTORY: LazyLock<Mutex<HashMap<String, Vec<EditHistoryEntry>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn bump_version() {
    *EDIT_VERSION.write() += 1;
}

pub fn get_latest_edit(note_id: &str) -> Option<EditInfo> {
    let cache = get_cache().lock().unwrap_or_else(|p| p.into_inner());
    cache.edits.get(note_id).cloned()
}

/// O(1) per-note tracked read of the latest kind-1010 edit for `note_id`.
/// Subscribes only to `note_id` instead of waking every mounted card via `EDIT_VERSION`.
pub fn get_latest_edit_tracked(note_id: &str) -> Option<EditInfo> {
    use crate::stores::entity_store::EntityStoreExt;
    let key = note_id.to_string();
    EDIT_REGISTRY
        .resolve()
        .get_tracked(&key)
        .or_else(|| get_latest_edit(note_id))
}

pub fn get_edit_history(note_id: &str) -> Vec<EditHistoryEntry> {
    EDIT_HISTORY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(note_id)
        .cloned()
        .unwrap_or_default()
}

/// Drop every cached edit and edit history (the logout registry). Edits are
/// not account data, but the next account's session must not start from a
/// cache derived under the previous one; it re-derives them from the events
/// it processes. The version bump re-evaluates every mounted consumer.
pub fn clear_edit_cache() {
    let mut cache = get_cache().lock().unwrap_or_else(|p| p.into_inner());
    cache.edits.clear();
    cache.order.clear();
    drop(cache);
    EDIT_HISTORY.lock().unwrap_or_else(|e| e.into_inner()).clear();
    if dioxus::core::Runtime::try_current().is_some() {
        use crate::stores::entity_store::EntityStoreExt;
        EDIT_REGISTRY.resolve().clear_entries();
    }
    bump_version();
}

/// Number of originals whose latest edit is cached (the bound is observable
/// by tests only).
#[cfg(any(test, feature = "test-support"))]
pub fn edit_cache_size() -> usize {
    get_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .edits
        .len()
}

fn append_to_history(key: &str, event: &NostrEvent) -> usize {
    let entry = EditHistoryEntry {
        content: event.content.clone(),
        timestamp: event.created_at.as_secs(),
        event_id: event.id.to_hex(),
    };
    let mut history = EDIT_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    if !history.contains_key(key) && history.len() >= MAX_CACHED_EDITS {
        // At the cap: forget the original whose newest edit is the oldest.
        let stale = history
            .iter()
            .filter_map(|(k, entries)| entries.last().map(|e| (e.timestamp, k)))
            .min_by_key(|(timestamp, _)| *timestamp)
            .map(|(_, k)| k.clone());
        if let Some(stale) = stale {
            history.remove(&stale);
        }
    }
    let entries = history.entry(key.to_string()).or_default();
    if entries.iter().any(|e| e.event_id == entry.event_id) {
        return entries.len();
    }
    entries.push(entry);
    entries.sort_compact_by_key(|e| e.timestamp);
    if entries.len() > MAX_HISTORY_PER_NOTE {
        // Sorted ascending: drop the oldest so the newest are the ones kept.
        let excess = entries.len() - MAX_HISTORY_PER_NOTE;
        entries.drain(..excess);
    }
    entries.len()
}

/// Apply a kind-1010 edit to the cache.
///
/// `original_author` is the author of the edited note and is mandatory: a
/// kind-1010 event from anyone else is not an edit of that note but an
/// attempt to replace its content (any signer can publish a kind-1010 event
/// referencing any note id), so it is dropped. Callers resolve the author
/// from the original event itself — never from the edit event.
pub fn process_edit_event(
    original_note_id: &EventId,
    edit_event: &NostrEvent,
    original_author: PublicKey,
) {
    // Attribution span: writes EDIT_VERSION / EDIT_HISTORY global signals;
    // called from both the interaction stream task and count processing.
    let _span = crate::platform::perf::begin("edit_cache");
    if edit_event.kind.as_u16() != KIND_NOTE_EDIT {
        return;
    }
    if edit_event.pubkey != original_author {
        return;
    }
    // NIP-40: ignore expired kind-1010 edit events (`exp <= now`).
    if nostrblue_protocol::event::is_event_expired_at(
        edit_event,
        crate::platform::timestamp::now_secs(),
    ) {
        return;
    }
    let key = original_note_id.to_hex();
    let history_len = append_to_history(&key, edit_event);
    let mut cache = get_cache().lock().unwrap_or_else(|p| p.into_inner());
    let new_created_at = edit_event.created_at.as_secs();
    let new_id_hex = edit_event.id.to_hex();
    let is_winner = match cache.edits.get(&key) {
        Some(existing) => edit_is_newer(
            new_created_at,
            &new_id_hex,
            existing.edited_at,
            &existing.edit_event_id,
        ),
        None => true,
    };
    let should_update = match cache.edits.get(&key) {
        Some(existing) => is_winner || history_len > existing.edit_count,
        None => true,
    };
    if should_update {
        let (edited_content, edited_at, edit_event_id, edited_tags) = match cache.edits.get(&key) {
            Some(existing) if !is_winner => (
                existing.edited_content.clone(),
                existing.edited_at,
                existing.edit_event_id.clone(),
                std::sync::Arc::clone(&existing.edited_tags),
            ),
            _ => (
                edit_event.content.clone(),
                new_created_at,
                new_id_hex,
                std::sync::Arc::new(edit_event.tags.iter().cloned().collect()),
            ),
        };
        let info = EditInfo {
            edited_content,
            edited_at,
            edit_event_id,
            edit_count: history_len.max(1),
            edited_tags,
        };
        insert_edit(&mut cache, key.clone(), info.clone());
        drop(cache);
        if dioxus::core::Runtime::try_current().is_some() {
            use crate::stores::entity_store::EntityStoreExt;
            EDIT_REGISTRY.resolve().insert_entry(key, info);
        }
        bump_version();
    }
}

pub fn apply_edits_to_event_map(
    edit_events: &[NostrEvent],
    event_map: &HashMap<String, NostrEvent>,
) {
    let mut edits_by_original: HashMap<String, Vec<&NostrEvent>> = HashMap::new();
    for event in edit_events {
        if event.kind.as_u16() != KIND_NOTE_EDIT {
            continue;
        }
        if let Some(original_id) = event.tags.event_ids().next() {
            let key = original_id.to_hex();
            edits_by_original.entry(key).or_default().push(event);
        }
    }
    let mut cache = get_cache().lock().unwrap_or_else(|p| p.into_inner());
    let mut registry_updates: Vec<(String, EditInfo)> = Vec::new();
    for (original_id_hex, edits) in edits_by_original {
        if let Some(original_event) = event_map.get(&original_id_hex) {
            let original_author = original_event.pubkey;
            let now_secs = crate::platform::timestamp::now_secs();
            let same_author_edits: Vec<&&NostrEvent> = edits
                .iter()
                .filter(|e| {
                    e.pubkey == original_author
                        && e.created_at >= original_event.created_at
                        && !nostrblue_protocol::event::is_event_expired_at(e, now_secs)
                })
                .collect();
            if same_author_edits.is_empty() {
                continue;
            }
            let mut history_len = 0usize;
            for edit in &same_author_edits {
                history_len = append_to_history(&original_id_hex, edit);
            }
            let latest = same_author_edits
                .iter()
                .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
                .unwrap();
            let new_created_at = latest.created_at.as_secs();
            let new_id_hex = latest.id.to_hex();
            let is_winner = match cache.edits.get(&original_id_hex) {
                Some(existing) => edit_is_newer(
                    new_created_at,
                    &new_id_hex,
                    existing.edited_at,
                    &existing.edit_event_id,
                ),
                None => true,
            };
            let should_update = match cache.edits.get(&original_id_hex) {
                Some(existing) => is_winner || history_len > existing.edit_count,
                None => true,
            };
            if should_update {
                let (edited_content, edited_at, edit_event_id, edited_tags) =
                    match cache.edits.get(&original_id_hex) {
                        Some(existing) if !is_winner => (
                            existing.edited_content.clone(),
                            existing.edited_at,
                            existing.edit_event_id.clone(),
                            std::sync::Arc::clone(&existing.edited_tags),
                        ),
                        _ => (
                            latest.content.clone(),
                            new_created_at,
                            new_id_hex,
                            std::sync::Arc::new(latest.tags.iter().cloned().collect()),
                        ),
                    };
                let info = EditInfo {
                    edited_content,
                    edited_at,
                    edit_event_id,
                    edit_count: history_len.max(same_author_edits.len()),
                    edited_tags,
                };
                insert_edit(&mut cache, original_id_hex.clone(), info.clone());
                registry_updates.push((original_id_hex, info));
            }
        }
    }
    drop(cache);
    if !registry_updates.is_empty() {
        if dioxus::core::Runtime::try_current().is_some() {
            use crate::stores::entity_store::EntityStoreExt;
            let registry = EDIT_REGISTRY.resolve();
            for (key, info) in registry_updates {
                registry.insert_entry(key, info);
            }
        }
        bump_version();
    }
}

/// Serializes the tests that read the process-wide `EDIT_CACHE` across
/// test modules (see `kind_1010_from_a_non_author_is_not_applied`).
#[cfg(any(test, feature = "test-support"))]
pub static EDIT_CACHE_TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    /// GlobalSignal access needs a Dioxus runtime on this thread. The dom
    /// must outlive the guard: it owns the runtime.
    fn runtime() -> (VirtualDom, dioxus::core::RuntimeGuard) {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let guard = dioxus::core::RuntimeGuard::new(vdom.runtime());
        (vdom, guard)
    }

    fn edit_event(keys: &Keys, original: EventId, content: &str) -> NostrEvent {
        EventBuilder::new(Kind::Custom(KIND_NOTE_EDIT), content)
            .tags(vec![Tag::parse(["e", &original.to_hex()]).unwrap()])
            .finalize(keys)
            .unwrap()
    }

    /// `EDIT_CACHE` is a process-wide static shared with the logout-registry
    /// test (`stores/account_reset.rs`), which clears it: every test that
    /// reads the cache holds this lock so a clear cannot land between
    /// another test's insert and its assertion.
    #[test]
    fn kind_1010_from_a_non_author_is_not_applied() {
        let _lock = EDIT_CACHE_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let (_vdom, _rt) = runtime();
        // Fresh id per run: the edit cache is a process-wide static.
        let original = EventId::from_slice(&[0xAB; 32]).unwrap();

        let author = Keys::generate();
        let impostor = Keys::generate();

        let forged = edit_event(&impostor, original, "replaced by a third party");
        process_edit_event(&original, &forged, author.public_key());
        assert_eq!(get_latest_edit(&original.to_hex()), None);
        assert!(get_edit_history(&original.to_hex()).is_empty());

        let genuine = edit_event(&author, original, "fixed a typo");
        process_edit_event(&original, &genuine, author.public_key());
        assert_eq!(
            get_latest_edit(&original.to_hex()).map(|e| e.edited_content),
            Some("fixed a typo".to_string())
        );
        assert_eq!(get_edit_history(&original.to_hex()).len(), 1);
    }

    /// A distinct 32-byte id per index (a byte pattern repeats, so only 256
    /// ids would exist): the index is repeated as a big-endian u32.
    fn original_id(index: usize) -> EventId {
        EventId::from_slice(&(index as u32).to_be_bytes().repeat(8)).unwrap()
    }

    #[test]
    fn edit_cache_is_bounded_and_evicts_first_in() {
        let _lock = EDIT_CACHE_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let (_vdom, _rt) = runtime();
        clear_edit_cache();
        let author = Keys::generate();

        // One more original than the cap: the first one entered is evicted.
        for index in 0..=MAX_CACHED_EDITS {
            let original = original_id(index);
            let edit = edit_event(&author, original, "edited");
            process_edit_event(&original, &edit, author.public_key());
        }
        assert_eq!(edit_cache_size(), MAX_CACHED_EDITS);
        assert_eq!(get_latest_edit(&original_id(0).to_hex()), None);
        assert!(get_latest_edit(&original_id(1).to_hex()).is_some());
        assert!(get_latest_edit(&original_id(MAX_CACHED_EDITS).to_hex()).is_some());

        // Refreshing an entry that is already cached does not count as a new
        // original: the cap holds and nothing else is evicted.
        let again = original_id(MAX_CACHED_EDITS);
        let edit = edit_event(&author, again, "edited again");
        process_edit_event(&again, &edit, author.public_key());
        assert_eq!(edit_cache_size(), MAX_CACHED_EDITS);
        assert!(get_latest_edit(&original_id(1).to_hex()).is_some());

        clear_edit_cache();
    }

    #[test]
    fn history_keeps_only_the_newest_edits_per_note() {
        let _lock = EDIT_CACHE_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let (_vdom, _rt) = runtime();
        clear_edit_cache();
        let author = Keys::generate();
        let original = EventId::from_slice(&[0xCD; 32]).unwrap();

        for index in 0..=(MAX_HISTORY_PER_NOTE as u64) {
            let mut edit = edit_event(&author, original, &format!("edit {index}"));
            // Finalization stamps `created_at` with the wall clock, so the
            // same second for every edit: order them explicitly.
            edit.created_at = Timestamp::from(index + 1);
            process_edit_event(&original, &edit, author.public_key());
        }
        let history = get_edit_history(&original.to_hex());
        assert_eq!(history.len(), MAX_HISTORY_PER_NOTE);
        // Ascending by time; the very first (oldest) edit is the one dropped.
        assert_eq!(history[0].content, "edit 1");
        assert_eq!(
            history.last().map(|e| e.content.clone()),
            Some(format!("edit {}", MAX_HISTORY_PER_NOTE))
        );
        clear_edit_cache();
    }

    #[test]
    fn clear_edit_cache_drops_edits_and_history() {
        let _lock = EDIT_CACHE_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let (_vdom, _rt) = runtime();
        let author = Keys::generate();
        let original = EventId::from_slice(&[0xEF; 32]).unwrap();
        let edit = edit_event(&author, original, "edited");
        process_edit_event(&original, &edit, author.public_key());
        assert!(get_latest_edit(&original.to_hex()).is_some());
        assert_eq!(get_edit_history(&original.to_hex()).len(), 1);
        let version_before = *EDIT_VERSION.read();

        clear_edit_cache();

        assert_eq!(get_latest_edit(&original.to_hex()), None);
        assert!(get_edit_history(&original.to_hex()).is_empty());
        assert_eq!(edit_cache_size(), 0);
        assert!(*EDIT_VERSION.read() > version_before);
    }

    #[test]
    fn apply_edits_to_event_map_populates_edit_registry() {
        let _lock = EDIT_CACHE_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let (_vdom, _rt) = runtime();
        clear_edit_cache();
        let author = Keys::generate();
        let original = EventBuilder::new(Kind::TextNote, "original")
            .custom_created_at(Timestamp::from(100))
            .finalize(&author)
            .unwrap();
        let edit = EventBuilder::new(Kind::Custom(KIND_NOTE_EDIT), "updated batch text")
            .custom_created_at(Timestamp::from(200))
            .tags(vec![Tag::parse(["e", &original.id.to_hex()]).unwrap()])
            .finalize(&author)
            .unwrap();
        let mut map = HashMap::new();
        map.insert(original.id.to_hex(), original.clone());

        apply_edits_to_event_map(&[edit], &map);

        use crate::stores::entity_store::EntityStoreExt;
        let reg_entry = EDIT_REGISTRY.resolve().peek_entry(&original.id.to_hex());
        assert_eq!(
            reg_entry.map(|e| e.edited_content),
            Some("updated batch text".to_string())
        );
        clear_edit_cache();
    }
}
