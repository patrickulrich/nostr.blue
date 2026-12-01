use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use nostr::event::Event as NostrEvent;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use super::nostr_client::edits::KIND_NOTE_EDIT;

#[derive(Clone, Debug, PartialEq)]
pub struct EditInfo {
    pub edited_content: String,
    pub edited_at: u64,
    pub edit_event_id: String,
    pub edit_count: usize,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct EditHistoryEntry {
    pub content: String,
    pub timestamp: u64,
    pub event_id: String,
    pub author: PublicKey,
}

struct EditCacheInner {
    edits: HashMap<String, EditInfo>,
}

static EDIT_CACHE: OnceLock<Mutex<EditCacheInner>> = OnceLock::new();

fn get_cache() -> &'static Mutex<EditCacheInner> {
    EDIT_CACHE.get_or_init(|| {
        Mutex::new(EditCacheInner {
            edits: HashMap::new(),
        })
    })
}

pub static EDIT_VERSION: GlobalSignal<u64> = Signal::global(|| 0);

pub static EDIT_HISTORY: GlobalSignal<HashMap<String, Vec<EditHistoryEntry>>> =
    Signal::global(HashMap::new);

fn bump_version() {
    *EDIT_VERSION.write() += 1;
}

pub fn get_latest_edit(note_id: &str) -> Option<EditInfo> {
    let cache = get_cache().lock().unwrap_or_else(|p| p.into_inner());
    cache.edits.get(note_id).cloned()
}

pub fn get_edit_history(note_id: &str) -> Vec<EditHistoryEntry> {
    EDIT_HISTORY
        .read()
        .get(note_id)
        .cloned()
        .unwrap_or_default()
}

fn append_to_history(key: &str, event: &NostrEvent) {
    let entry = EditHistoryEntry {
        content: event.content.clone(),
        timestamp: event.created_at.as_secs(),
        event_id: event.id.to_hex(),
        author: event.pubkey,
    };
    let mut history = EDIT_HISTORY.write();
    let entries = history.entry(key.to_string()).or_default();
    if let Some(_pos) = entries.iter().position(|e| e.event_id == entry.event_id) {
        return;
    }
    entries.push(entry);
    entries.sort_by_key(|e| e.timestamp);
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
    append_to_history(&original_note_id.to_hex(), edit_event);
    let mut cache = get_cache().lock().unwrap_or_else(|p| p.into_inner());
    let key = original_note_id.to_hex();
    let new_created_at = edit_event.created_at.as_secs();
    let should_update = match cache.edits.get(&key) {
        Some(existing) => new_created_at > existing.edited_at,
        None => true,
    };
    if should_update {
        let edit_count = cache.edits.get(&key).map(|e| e.edit_count + 1).unwrap_or(1);
        cache.edits.insert(
            key,
            EditInfo {
                edited_content: edit_event.content.clone(),
                edited_at: new_created_at,
                edit_event_id: edit_event.id.to_hex(),
                edit_count,
            },
        );
        drop(cache);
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
    let mut changed = false;
    for (original_id_hex, edits) in edits_by_original {
        if let Some(original_event) = event_map.get(&original_id_hex) {
            let original_author = original_event.pubkey;
            let same_author_edits: Vec<&&NostrEvent> = edits
                .iter()
                .filter(|e| e.pubkey == original_author)
                .collect();
            if same_author_edits.is_empty() {
                continue;
            }
            for edit in &same_author_edits {
                append_to_history(&original_id_hex, edit);
            }
            let latest = same_author_edits
                .iter()
                .max_by_key(|e| e.created_at)
                .unwrap();
            let new_created_at = latest.created_at.as_secs();
            let should_update = match cache.edits.get(&original_id_hex) {
                Some(existing) => new_created_at > existing.edited_at,
                None => true,
            };
            if should_update {
                cache.edits.insert(
                    original_id_hex,
                    EditInfo {
                        edited_content: latest.content.clone(),
                        edited_at: new_created_at,
                        edit_event_id: latest.id.to_hex(),
                        edit_count: same_author_edits.len(),
                    },
                );
                changed = true;
            }
        }
    }
    drop(cache);
    if changed {
        bump_version();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    /// GlobalSignal access needs a Dioxus runtime on this thread. The dom
    /// must outlive the guard: it owns the runtime.
    fn runtime() -> (VirtualDom, dioxus_core::RuntimeGuard) {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let guard = dioxus_core::RuntimeGuard::new(vdom.runtime());
        (vdom, guard)
    }

    fn edit_event(keys: &Keys, original: EventId, content: &str) -> NostrEvent {
        EventBuilder::new(Kind::Custom(KIND_NOTE_EDIT), content)
            .tags(vec![Tag::parse(["e", &original.to_hex()]).unwrap()])
            .finalize(keys)
            .unwrap()
    }

    #[test]
    fn kind_1010_from_a_non_author_is_not_applied() {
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
}
