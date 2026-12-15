//! Pinned notes (NIP-51 kind 10001).
//!
//! The list is one replaceable event of `e` tags. Every change is published
//! as a tag delta on the newest version of that event through
//! [`crate::stores::replaceable_publish::publish_verified_replaceable`]: the
//! base is resolved and verified first, and every tag the delta does not
//! name is carried over, so relay hints and another device's changes survive
//! an edit. The local signal is updated optimistically and reverted exactly
//! for the change whose publish failed.
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::replaceable_publish::{
    ListChange, ListMutation, ListSyncCell, ListSyncStatus, OptimisticList, OptimisticListSync,
};
use crate::stores::{auth_store, nostr_client};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use dioxus_stores::Store;
use nostr_sdk::prelude::{Event, EventId, Filter, Kind, PublicKey, Tag};
use std::future::Future;

/// Store for pinned event IDs with fine-grained reactivity
#[derive(Clone, Debug, Default, Store)]
pub struct PinnedEventsStore {
    pub data: Vec<String>,
}
/// Global store to track pinned event IDs (current user's pins)
pub static PINNED_EVENTS: dioxus_stores::GlobalStore<PinnedEventsStore> =
    Global::new(PinnedEventsStore::default);
/// O(1) per-event-ID reactive mirror of [`PINNED_EVENTS`] so open menus / cards
/// subscribe only to their own event ID instead of re-rendering all cards when
/// any note is pinned or unpinned.
pub static PINNED_REGISTRY: GlobalEntityStore<String, bool> =
    Global::new(|| EntityMap::new(1_024));
/// Global signal to track pinned notes sync status
pub static PINNED_SYNC_STATUS: GlobalSignal<ListSyncStatus> =
    Signal::global(|| ListSyncStatus::Idle);

fn sync_pinned_registry(pins: &[String]) {
    if dioxus_core::Runtime::try_current().is_none() {
        return;
    }
    let reg = PINNED_REGISTRY.resolve();
    let keep: std::collections::HashSet<&str> = pins.iter().map(String::as_str).collect();
    reg.retain_entries(|k, _| keep.contains(k.as_str()));
    for id in pins {
        reg.insert_entry(id.clone(), true);
    }
}

/// An event ID as kept in [`PINNED_EVENTS`]; anything else is refused, so a
/// malformed reference never reaches the wire.
fn parse_pin_reference(event_id: &str) -> Result<String, String> {
    EventId::from_hex(event_id)
        .map(|_| event_id.to_string())
        .map_err(|e| format!("Invalid event ID '{}': {}", event_id, e))
}

/// Whether `tag` pins `event_id`, whatever else it carries (relay hint).
fn is_pin_tag_for(event_id: &str, tag: &Tag) -> bool {
    tag.kind() == "e" && tag.content() == Some(event_id)
}

/// The remove predicate for `event_id`.
fn names_pin(event_id: &str) -> impl Fn(&Tag) -> bool + Send + Sync + 'static {
    let event_id = event_id.to_string();
    move |tag| is_pin_tag_for(&event_id, tag)
}

/// The pin list as [`OptimisticListSync`] drives it.
struct PinList;

/// The list's bookkeeping for the shared sync.
static SYNC: ListSyncCell<String> = ListSyncCell::new();

type ListSync = OptimisticListSync<PinList>;

impl OptimisticList for PinList {
    type Entry = String;
    const KIND: Kind = Kind::PinList;
    const EVENT_TYPE: QueueEventType = QueueEventType::Bookmark;
    const NAME: &'static str = "pin list";

    fn read() -> Vec<String> {
        PINNED_EVENTS.resolve().data().peek().clone()
    }
    fn write(pins: Vec<String>) {
        sync_pinned_registry(&pins);
        *PINNED_EVENTS.resolve().data().write() = pins;
    }
    fn set_status(status: ListSyncStatus) {
        *PINNED_SYNC_STATUS.write() = status;
    }
    fn reload() -> impl Future<Output = Result<(), String>> {
        init_pinned_notes()
    }

    /// A pin removes nothing: a tag already naming the event is left exactly
    /// as it is, relay hint included. An unpin drops only the tags naming the
    /// event.
    fn mutation(change: &ListChange<String>) -> ListMutation {
        match change {
            ListChange::Add(event_id) => ListMutation::add(Tag::event(
                EventId::from_hex(event_id).expect("validated event ID"),
            )),
            ListChange::Remove(event_id) => ListMutation::remove_where(names_pin(event_id)),
        }
    }
    fn cell() -> &'static ListSyncCell<String> {
        &SYNC
    }
}

/// Initialize pinned notes by fetching from relays for the current user
pub async fn init_pinned_notes() -> Result<(), String> {
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    log::info!("Loading pinned notes for {}", pubkey_str);
    let filter = Filter::new().author(pubkey).kind(Kind::PinList).limit(1);
    nostr_client::ensure_relays_ready(&client).await;
    match crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Auto(vec![filter]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    {
        Ok(events) => {
            // A replaceable event: when relays disagree, the newest version wins.
            let pinned: Vec<String> = events
                .into_iter()
                .max_by_key(|event| event.created_at)
                .map(|event| event.tags.event_ids().map(|id| id.to_hex()).collect())
                .unwrap_or_default();
            log::info!("Loaded {} pinned notes", pinned.len());
            sync_pinned_registry(&pinned);
            *PINNED_EVENTS.resolve().data().write() = pinned;
            Ok(())
        }
        Err(e) => {
            log::error!("Failed to fetch pinned notes: {}", e);
            Err(format!("Failed to fetch pinned notes: {}", e))
        }
    }
}

/// Fetch pinned notes for any user (returns pin IDs and the actual events)
pub async fn fetch_pinned_notes_for_user(
    pubkey_str: &str,
) -> Result<(Vec<String>, Vec<Event>), String> {
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let pubkey = PublicKey::parse(pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = Filter::new().author(pubkey).kind(Kind::PinList).limit(1);
    nostr_client::ensure_relays_ready(&client).await;
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Auto(vec![filter]),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("Failed to fetch pinned notes list: {}", e))?;
    let pin_list = events.into_iter().max_by_key(|event| event.created_at);
    if let Some(list_event) = pin_list {
        let pin_ids: Vec<String> = list_event.tags.event_ids().map(|id| id.to_hex()).collect();
        if pin_ids.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let event_ids: Vec<EventId> = pin_ids
            .iter()
            .filter_map(|id| EventId::from_hex(id).ok())
            .collect();
        let events_filter = Filter::new().ids(event_ids).limit(20);
        let pinned_events = crate::stores::nostr_client::fetch_with_client(
            &client,
            crate::stores::nostr_client::FetchTarget::Auto(vec![events_filter]),
            crate::stores::nostr_client::FetchProfile::Std,
        )
        .await
        .map_err(|e| format!("Failed to fetch pinned events: {}", e))?;
        Ok((pin_ids, pinned_events))
    } else {
        Ok((Vec::new(), Vec::new()))
    }
}

/// Check if an event is pinned by the current user (untracked snapshot).
pub fn is_pinned(event_id: &str) -> bool {
    PINNED_EVENTS
        .resolve()
        .data()
        .peek()
        .contains(&event_id.to_string())
}

/// Check if an event is pinned with O(1) per-event reactivity via [`PINNED_REGISTRY`].
pub fn is_pinned_tracked(event_id: &str) -> bool {
    let key = event_id.to_string();
    PINNED_REGISTRY
        .resolve()
        .get_tracked(&key)
        .unwrap_or_else(|| is_pinned(event_id))
}

/// Add event to pinned notes
///
/// # Arguments
/// * `event_id` - The event ID to pin
pub async fn pin_event(event_id: String) -> Result<(), String> {
    let event_id = parse_pin_reference(&event_id)?;
    if is_pinned(&event_id) {
        return Ok(());
    }
    ListSync::apply(ListChange::Add(event_id)).await
}
/// Remove event from pinned notes
///
/// # Arguments
/// * `event_id` - The event ID to unpin
pub async fn unpin_event(event_id: String) -> Result<(), String> {
    let event_id = parse_pin_reference(&event_id)?;
    ListSync::apply(ListChange::Remove(event_id)).await
}




/// Reset the in-memory list for the logout registry
/// (`stores::account_reset`): the list, the sync status and the failed
/// changes — a change that failed for the account being logged out must not
/// be retried, and so published, under the next account's key. The
/// kind-10001 event on the relays is untouched; the next login reloads it.
pub fn reset_pinned_notes() {
    if dioxus_core::Runtime::try_current().is_some() {
        PINNED_REGISTRY.resolve().clear_entries();
    }
    *PINNED_EVENTS.resolve().data().write() = Vec::new();
    ListSync::dismiss()
}
/// Get the total number of pinned notes
#[cfg(test)]
pub fn get_pinned_count() -> usize {
    PINNED_EVENTS.resolve().data().peek().len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::replaceable_publish::preview_mutation;
    use nostr::event::{EventBuilder, FinalizeEvent};

    fn id(byte: u8) -> String {
        EventId::from_slice(&[byte; 32]).unwrap().to_hex()
    }

    fn tag(parts: &[&str]) -> Tag {
        Tag::parse(parts.iter().copied()).unwrap()
    }

    #[test]
    fn an_unpin_matches_every_variant_of_the_id_and_nothing_else() {
        let pinned = id(1);
        let names_pinned = names_pin(&pinned);
        assert!(names_pinned(&tag(&["e", &pinned])));
        assert!(names_pinned(&tag(&["e", &pinned, "wss://relay.example"])));
        assert!(!names_pinned(&tag(&["e", &id(2)])));
        assert!(!names_pinned(&tag(&["a", &pinned])));
        assert!(!names_pinned(&tag(&["p", &pinned])));
        assert!(!names_pinned(&tag(&["e"])));
    }

    #[test]
    fn a_pin_writes_the_tag_an_unpin_then_matches() {
        let event_id = id(3);
        let pinned_tag = Tag::event(EventId::from_hex(&event_id).unwrap());
        assert_eq!(pinned_tag.as_slice(), vec!["e", event_id.as_str()]);
        assert!(names_pin(&event_id)(&pinned_tag));
    }

    /// What reaches the wire: the change, on the whole list — a relay hint
    /// on a kept pin and a tag this client does not read stay.
    #[test]
    fn a_change_reaches_the_wire_as_a_delta_on_the_whole_list() {
        let (note, other) = (id(1), id(2));
        let base = EventBuilder::new(Kind::PinList, "")
            .tags(vec![
                tag(&["alt", "Pinned notes"]),
                tag(&["e", &note, "wss://relay.example"]),
                tag(&["x", "not-read-by-this-client"]),
            ])
            .finalize(&nostr::key::Keys::generate())
            .unwrap();
        let added = preview_mutation(
            Some(&base),
            &PinList::mutation(&ListChange::Add(other.clone())),
            None,
        );
        assert_eq!(
            added,
            vec![
                tag(&["alt", "Pinned notes"]),
                tag(&["e", &note, "wss://relay.example"]),
                tag(&["x", "not-read-by-this-client"]),
                tag(&["e", &other]),
            ]
        );
        let removed = preview_mutation(
            Some(&base),
            &PinList::mutation(&ListChange::Remove(note.clone())),
            None,
        );
        assert_eq!(
            removed,
            vec![tag(&["alt", "Pinned notes"]), tag(&["x", "not-read-by-this-client"])]
        );
    }

    #[test]
    fn malformed_event_ids_are_refused_before_any_publish() {
        assert_eq!(parse_pin_reference(&id(1)).unwrap(), id(1));
        let coordinate =
            "34550:63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a:we";
        for bad in ["", "hello", coordinate] {
            assert!(parse_pin_reference(bad).is_err(), "{bad}");
        }
    }
}
