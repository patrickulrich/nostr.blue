//! Pinned notes (NIP-51 kind 10001).
//!
//! The list is one replaceable event of `e` tags. Every change is published
//! as a tag delta on the newest version of that event through
//! [`crate::stores::replaceable_publish::publish_verified_replaceable`]: the
//! base is resolved and verified first, and every tag the delta does not
//! name is carried over, so relay hints and another device's changes survive
//! an edit. The local signal is updated optimistically and reverted exactly
//! for the change whose publish failed.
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
use nostr_sdk::prelude::{Event, EventId, Filter, Kind, PublicKey, Tag};
use std::time::Duration;

/// Store for pinned event IDs with fine-grained reactivity
#[derive(Clone, Debug, Default, Store)]
pub struct PinnedEventsStore {
    pub data: Vec<String>,
}
/// Global signal to track pinned event IDs (current user's pins)
pub static PINNED_EVENTS: GlobalSignal<Store<PinnedEventsStore>> =
    Signal::global(|| Store::new(PinnedEventsStore::default()));
/// Sync status for pinned notes publishing
#[derive(Clone, Debug, PartialEq)]
pub enum PinnedSyncStatus {
    /// No pending operations
    Idle,
    /// Publishing to relays in progress
    Syncing,
    /// Publish failed with error message
    Failed { error: String },
}
/// Global signal to track pinned notes sync status
pub static PINNED_SYNC_STATUS: GlobalSignal<PinnedSyncStatus> =
    Signal::global(|| PinnedSyncStatus::Idle);

/// One change to the pin list, applied as a delta to the newest version of
/// kind 10001.
#[derive(Clone, Debug, PartialEq, Eq)]
enum PinDelta {
    /// Pin `event_id`: `["e", <id>]`.
    Pin(String),
    /// Remove every tag pinning `event_id`, whatever else it carries.
    Unpin(String),
}

/// Changes whose publish failed, kept for [`retry_pinned_publish`]. They are
/// reverted in the local signal until then.
static FAILED_DELTAS: std::sync::Mutex<Vec<PinDelta>> = std::sync::Mutex::new(Vec::new());

/// Serializes pin-list publishes. The helper's own lock covers signing and
/// enqueueing only; delivery is asynchronous, and the publish queue keeps
/// only the newest queued version of a replaceable event — two changes in
/// flight at once would drop the first.
static PUBLISH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Retries for a publish that failed for a reason that can clear on its own.
const MAX_RETRIES: u32 = 3;
/// How long to wait for the publish queue to deliver an event before the
/// next change is published anyway.
const DELIVERY_WAIT: Duration = Duration::from_secs(10);
const DELIVERY_POLL: Duration = Duration::from_millis(100);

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

fn failed_deltas() -> std::sync::MutexGuard<'static, Vec<PinDelta>> {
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
                "Pin list event {event_id} is still queued after {waited:?}; continuing"
            );
            return;
        }
        crate::platform::timer::sleep(DELIVERY_POLL).await;
        waited += DELIVERY_POLL;
    }
}

impl PinDelta {
    fn event_id(&self) -> &str {
        match self {
            Self::Pin(event_id) | Self::Unpin(event_id) => event_id,
        }
    }

    /// The change as the helper applies it. A pin removes nothing: a tag
    /// already naming the event is left exactly as it is, relay hint
    /// included. An unpin drops only the tags naming the event.
    fn mutation(&self) -> ListMutation {
        match self {
            Self::Pin(event_id) => ListMutation::add(Tag::event(
                EventId::from_hex(event_id).expect("validated event ID"),
            )),
            Self::Unpin(event_id) => ListMutation::remove_where(names_pin(event_id)),
        }
    }

    /// Reflect the change in the local signal before it is published.
    fn apply_locally(&self) {
        let mut pins = PINNED_EVENTS.peek().data().peek().clone();
        match self {
            Self::Pin(event_id) => {
                if !pins.contains(event_id) {
                    pins.push(event_id.clone());
                }
            }
            Self::Unpin(event_id) => pins.retain(|pinned| pinned != event_id),
        }
        *PINNED_EVENTS.peek().data().write() = pins;
    }

    /// Undo the change in the local signal after its publish failed.
    fn revert_locally(&self) {
        let mut pins = PINNED_EVENTS.peek().data().peek().clone();
        match self {
            Self::Pin(event_id) => pins.retain(|pinned| pinned != event_id),
            Self::Unpin(event_id) => {
                if !pins.contains(event_id) {
                    pins.push(event_id.clone());
                }
            }
        }
        *PINNED_EVENTS.peek().data().write() = pins;
    }
}

/// Publish one change on the newest version of the pin list, retrying
/// transient failures with backoff and waiting for delivery.
async fn publish_delta(delta: &PinDelta) -> Result<Published, VerifiedPublishError> {
    let _serialized = PUBLISH_LOCK.lock().await;
    *PINNED_SYNC_STATUS.write() = PinnedSyncStatus::Syncing;
    let mut retry_count = 0u32;
    let result = loop {
        match publish_verified_replaceable(
            Kind::PinList,
            None,
            delta.mutation(),
            QueueEventType::Bookmark,
        )
        .await
        {
            Err(error) if is_transient(&error) && retry_count < MAX_RETRIES => {
                let delay = Duration::from_millis(1000 << retry_count);
                log::warn!("Pinned notes publish failed ({error}); retrying in {delay:?}");
                crate::platform::timer::sleep(delay).await;
                retry_count += 1;
            }
            result => break result,
        }
    };
    match &result {
        Ok(published) => {
            wait_for_delivery(published.event_id).await;
            *PINNED_SYNC_STATUS.write() = PinnedSyncStatus::Idle;
        }
        Err(error) => {
            *PINNED_SYNC_STATUS.write() = PinnedSyncStatus::Failed {
                error: error.to_string(),
            };
        }
    }
    result
}

/// Reflect `delta` in the signal, publish it, and revert it locally if the
/// publish failed — so the UI never shows a pin that is not on the user's
/// relays. A publish that changed nothing means the verified list already
/// matched the request and the signal did not: reload it.
async fn apply_delta(delta: PinDelta) -> Result<(), String> {
    delta.apply_locally();
    match publish_delta(&delta).await {
        Ok(published) if published.changed => {
            failed_deltas().retain(|failed| failed.event_id() != delta.event_id());
            Ok(())
        }
        Ok(_) => {
            failed_deltas().retain(|failed| failed.event_id() != delta.event_id());
            if let Err(e) = init_pinned_notes().await {
                log::warn!("Could not reload pinned notes after an unchanged publish: {e}");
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
            *PINNED_EVENTS.peek().data().write() = pinned;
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

/// Check if an event is pinned by the current user
pub fn is_pinned(event_id: &str) -> bool {
    PINNED_EVENTS
        .read()
        .data()
        .read()
        .contains(&event_id.to_string())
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
    apply_delta(PinDelta::Pin(event_id)).await
}

/// Remove event from pinned notes
///
/// # Arguments
/// * `event_id` - The event ID to unpin
pub async fn unpin_event(event_id: String) -> Result<(), String> {
    let event_id = parse_pin_reference(&event_id)?;
    apply_delta(PinDelta::Unpin(event_id)).await
}

/// Undo, in the local signal, every change whose publish failed (they were
/// reverted as they failed) and clear the failure.
#[allow(dead_code)]
pub fn rollback_pinned_notes() {
    let deltas = std::mem::take(&mut *failed_deltas());
    for delta in &deltas {
        delta.revert_locally();
    }
    *PINNED_SYNC_STATUS.write() = PinnedSyncStatus::Idle;
}

/// Retry the changes whose publish failed, in order. Each is applied
/// optimistically again and reverted again if it still fails; the changes
/// after a failing one stay queued for the next retry.
#[allow(dead_code)]
pub async fn retry_pinned_publish() {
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
pub fn dismiss_pinned_error() {
    failed_deltas().clear();
    *PINNED_SYNC_STATUS.write() = PinnedSyncStatus::Idle;
}

/// Reset the in-memory list for the logout registry
/// (`stores::account_reset`): the optimistic signal, the sync status and the
/// failed deltas — a change that failed for the account being logged out
/// must not be retried, and so published, under the next account's key. The
/// kind-10001 event on the relays is untouched; the next login reloads it.
pub fn reset_pinned_notes() {
    *PINNED_EVENTS.peek().data().write() = Vec::new();
    *PINNED_SYNC_STATUS.write() = PinnedSyncStatus::Idle;
    failed_deltas().clear();
}

/// Get the total number of pinned notes
#[allow(dead_code)]
pub fn get_pinned_count() -> usize {
    PINNED_EVENTS.peek().data().peek().len()
}

#[cfg(test)]
mod tests {
    use super::*;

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
