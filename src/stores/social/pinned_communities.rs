//! Pinned Communities Store
//!
//! Manages the user's pinned communities as the NIP-51 kind 10004
//! (Communities) list: one replaceable event of `a` tags.
//!
//! Every change is published as a tag delta on the newest version of that
//! event through
//! [`crate::stores::replaceable_publish::publish_verified_replaceable`]: the
//! base is resolved and verified first, and every tag the delta does not
//! name is carried over, so relay hints and another device's changes
//! survive an edit. The local signal is updated optimistically and reverted
//! exactly for the change whose publish failed; delivery retries are the
//! publish queue's.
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
use nostr_sdk::prelude::{EventId, Filter, Kind, PublicKey, Tag, Tags};

use super::community_store::KIND_COMMUNITY_DEFINITION;
use std::collections::HashSet;
use std::time::Duration;

/// Store for pinned community a_tags with fine-grained reactivity
#[derive(Clone, Debug, Default, Store)]
pub struct PinnedCommunitiesStore {
    pub data: Vec<String>,
}
/// Global signal to track pinned community a_tags (current user's pins)
pub static PINNED_COMMUNITIES: GlobalSignal<Store<PinnedCommunitiesStore>> =
    Signal::global(|| Store::new(PinnedCommunitiesStore::default()));
/// Sync status for pinned communities publishing
#[derive(Clone, Debug, PartialEq)]
pub enum PinnedCommunitiesSyncStatus {
    /// No pending operations
    Idle,
    /// Publishing to relays in progress
    Syncing,
    /// Publish failed with error message
    Failed { error: String },
}
/// Global signal to track pinned communities sync status
pub static PINNED_COMMUNITIES_SYNC_STATUS: GlobalSignal<PinnedCommunitiesSyncStatus> =
    Signal::global(|| PinnedCommunitiesSyncStatus::Idle);

/// One change to the pinned-communities list, applied as a delta to the
/// newest version of kind 10004.
#[derive(Clone, Debug, PartialEq, Eq)]
enum CommunityDelta {
    /// Pin `a_tag`: `["a", <34550:pubkey:d>]`.
    Pin(String),
    /// Remove every tag pinning `a_tag`, whatever else it carries.
    Unpin(String),
}

/// Changes whose publish failed, kept for
/// [`retry_pinned_communities_publish`]. They are reverted in the local
/// signal until then.
static FAILED_DELTAS: std::sync::Mutex<Vec<CommunityDelta>> =
    std::sync::Mutex::new(Vec::new());

/// Serializes pinned-communities publishes. The helper's own lock covers
/// signing and enqueueing only; delivery is asynchronous, and the publish
/// queue keeps only the newest queued version of a replaceable event — two
/// changes in flight at once would drop the first.
static PUBLISH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Retries for a publish that failed for a reason that can clear on its own.
const MAX_RETRIES: u32 = 3;
/// How long to wait for the publish queue to deliver an event before the
/// next change is published anyway.
const DELIVERY_WAIT: Duration = Duration::from_secs(10);
const DELIVERY_POLL: Duration = Duration::from_millis(100);

/// Initialize pinned communities by fetching from relays for the current user
pub async fn init_pinned_communities() -> Result<(), String> {
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    log::info!("Loading pinned communities for {}", pubkey_str);
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::Communities)
        .limit(1);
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
            let pinned = events
                .into_iter()
                .max_by_key(|event| event.created_at)
                .map(|event| pinned_communities_from_tags(&event.tags))
                .unwrap_or_default();
            log::info!("Loaded {} pinned communities", pinned.len());
            *PINNED_COMMUNITIES.peek().data().write() = pinned;
            Ok(())
        }
        Err(e) => {
            log::error!("Failed to fetch pinned communities: {}", e);
            Err(format!("Failed to fetch pinned communities: {}", e))
        }
    }
}

/// The communities a pinned-communities list event holds, in list order and
/// without duplicates.
fn pinned_communities_from_tags(tags: &Tags) -> Vec<String> {
    let mut seen = HashSet::new();
    tags.iter()
        .filter(|tag| tag.kind() == "a")
        .filter_map(|tag| tag.content())
        .filter(|a_tag| seen.insert((*a_tag).to_string()))
        .map(str::to_string)
        .collect()
}

/// Check if a community is pinned by the current user
pub fn is_community_pinned(a_tag: &str) -> bool {
    PINNED_COMMUNITIES
        .read()
        .data()
        .read()
        .contains(&a_tag.to_string())
}

/// Get all pinned community a_tags
pub fn get_pinned_communities() -> Vec<String> {
    PINNED_COMMUNITIES.read().data().read().clone()
}

/// Get pinned communities as a HashSet for efficient lookup
pub fn get_pinned_communities_set() -> HashSet<String> {
    PINNED_COMMUNITIES
        .read()
        .data()
        .read()
        .iter()
        .cloned()
        .collect()
}

/// A community as kept in [`PINNED_COMMUNITIES`]: a `34550:<pubkey>:<id>`
/// coordinate (`a` tag). Anything else is refused, so a malformed reference
/// never reaches the wire.
fn parse_community_a_tag(a_tag: &str) -> Result<String, String> {
    if parse_a_tag_to_coordinate(a_tag).is_some() {
        Ok(a_tag.to_string())
    } else {
        Err(format!(
            "Invalid community '{}': expected a {KIND_COMMUNITY_DEFINITION}:<pubkey>:<id> coordinate",
            a_tag
        ))
    }
}

/// Whether `tag` pins `a_tag`, whatever else it carries (relay hint).
fn is_community_tag_for(a_tag: &str, tag: &Tag) -> bool {
    tag.kind() == "a" && tag.content() == Some(a_tag)
}

/// The tag that pins `a_tag` on the wire.
fn community_tag(a_tag: &str) -> Tag {
    Tag::custom("a", [a_tag.to_string()])
}

/// The remove predicate for `a_tag`.
fn names_community(a_tag: &str) -> impl Fn(&Tag) -> bool + Send + Sync + 'static {
    let a_tag = a_tag.to_string();
    move |tag| is_community_tag_for(&a_tag, tag)
}

fn failed_deltas() -> std::sync::MutexGuard<'static, Vec<CommunityDelta>> {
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
                "Pinned communities event {event_id} is still queued after {waited:?}; \
                 continuing"
            );
            return;
        }
        crate::platform::timer::sleep(DELIVERY_POLL).await;
        waited += DELIVERY_POLL;
    }
}

impl CommunityDelta {
    fn a_tag(&self) -> &str {
        match self {
            Self::Pin(a_tag) | Self::Unpin(a_tag) => a_tag,
        }
    }

    /// The change as the helper applies it. A pin removes nothing: a tag
    /// already naming the community is left exactly as it is, relay hint
    /// included. An unpin drops only the tags naming the community.
    fn mutation(&self) -> ListMutation {
        match self {
            Self::Pin(a_tag) => ListMutation::add(community_tag(a_tag)),
            Self::Unpin(a_tag) => ListMutation::remove_where(names_community(a_tag)),
        }
    }

    /// Reflect the change in the local signal before it is published.
    fn apply_locally(&self) {
        let mut pins = PINNED_COMMUNITIES.peek().data().peek().clone();
        match self {
            Self::Pin(a_tag) => {
                if !pins.contains(a_tag) {
                    pins.push(a_tag.clone());
                }
            }
            Self::Unpin(a_tag) => pins.retain(|pinned| pinned != a_tag),
        }
        *PINNED_COMMUNITIES.peek().data().write() = pins;
    }

    /// Undo the change in the local signal after its publish failed.
    fn revert_locally(&self) {
        let mut pins = PINNED_COMMUNITIES.peek().data().peek().clone();
        match self {
            Self::Pin(a_tag) => pins.retain(|pinned| pinned != a_tag),
            Self::Unpin(a_tag) => {
                if !pins.contains(a_tag) {
                    pins.push(a_tag.clone());
                }
            }
        }
        *PINNED_COMMUNITIES.peek().data().write() = pins;
    }
}

/// Publish one change on the newest version of the pinned-communities list,
/// retrying transient failures with backoff and waiting for delivery.
async fn publish_delta(
    delta: &CommunityDelta,
) -> Result<Published, VerifiedPublishError> {
    let _serialized = PUBLISH_LOCK.lock().await;
    *PINNED_COMMUNITIES_SYNC_STATUS.write() = PinnedCommunitiesSyncStatus::Syncing;
    let mut retry_count = 0u32;
    let result = loop {
        match publish_verified_replaceable(
            Kind::Communities,
            None,
            delta.mutation(),
            QueueEventType::Community,
        )
        .await
        {
            Err(error) if is_transient(&error) && retry_count < MAX_RETRIES => {
                let delay = Duration::from_millis(1000 << retry_count);
                log::warn!("Pinned communities publish failed ({error}); retrying in {delay:?}");
                crate::platform::timer::sleep(delay).await;
                retry_count += 1;
            }
            result => break result,
        }
    };
    match &result {
        Ok(published) => {
            wait_for_delivery(published.event_id).await;
            *PINNED_COMMUNITIES_SYNC_STATUS.write() = PinnedCommunitiesSyncStatus::Idle;
        }
        Err(error) => {
            *PINNED_COMMUNITIES_SYNC_STATUS.write() = PinnedCommunitiesSyncStatus::Failed {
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
async fn apply_delta(delta: CommunityDelta) -> Result<(), String> {
    delta.apply_locally();
    match publish_delta(&delta).await {
        Ok(published) if published.changed => {
            failed_deltas().retain(|failed| failed.a_tag() != delta.a_tag());
            Ok(())
        }
        Ok(_) => {
            failed_deltas().retain(|failed| failed.a_tag() != delta.a_tag());
            if let Err(e) = init_pinned_communities().await {
                log::warn!("Could not reload pinned communities after an unchanged publish: {e}");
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

/// Pin a community
///
/// # Arguments
/// * `a_tag` - The community coordinate, `34550:<pubkey>:<id>`
pub async fn pin_community(a_tag: String) -> Result<(), String> {
    let a_tag = parse_community_a_tag(&a_tag)?;
    if is_community_pinned(&a_tag) {
        return Ok(());
    }
    apply_delta(CommunityDelta::Pin(a_tag)).await
}

/// Unpin a community
///
/// # Arguments
/// * `a_tag` - The community coordinate, `34550:<pubkey>:<id>`
pub async fn unpin_community(a_tag: String) -> Result<(), String> {
    let a_tag = parse_community_a_tag(&a_tag)?;
    apply_delta(CommunityDelta::Unpin(a_tag)).await
}

/// Parse a_tag string to Coordinate
/// Format: "34550:pubkey:d_tag"
fn parse_a_tag_to_coordinate(a_tag: &str) -> Option<Coordinate> {
    let parts: Vec<&str> = a_tag.splitn(3, ':').collect();
    if parts.len() != 3 {
        return None;
    }
    let kind_num: u16 = parts[0].parse().ok()?;
    if kind_num != KIND_COMMUNITY_DEFINITION {
        return None;
    }
    let pubkey = PublicKey::from_hex(parts[1]).ok()?;
    let identifier = parts[2];
    Some(Coordinate::new(Kind::Custom(kind_num), pubkey).identifier(identifier))
}

/// Undo, in the local signal, every change whose publish failed (they were
/// reverted as they failed) and clear the failure.
#[allow(dead_code)]
pub fn rollback_pinned_communities() {
    let deltas = std::mem::take(&mut *failed_deltas());
    for delta in &deltas {
        delta.revert_locally();
    }
    *PINNED_COMMUNITIES_SYNC_STATUS.write() = PinnedCommunitiesSyncStatus::Idle;
}

/// Retry the changes whose publish failed, in order. Each is applied
/// optimistically again and reverted again if it still fails; the changes
/// after a failing one stay queued for the next retry.
#[allow(dead_code)]
pub async fn retry_pinned_communities_publish() {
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
pub fn dismiss_pinned_communities_error() {
    failed_deltas().clear();
    *PINNED_COMMUNITIES_SYNC_STATUS.write() = PinnedCommunitiesSyncStatus::Idle;
}

/// Reset the in-memory list for the logout registry
/// (`stores::account_reset`): the optimistic signal, the sync status and the
/// failed deltas — a change that failed for the account being logged out
/// must not be retried, and so published, under the next account's key. The
/// kind-10004 event on the relays is untouched; the next login reloads it.
pub fn reset_pinned_communities() {
    *PINNED_COMMUNITIES.peek().data().write() = Vec::new();
    *PINNED_COMMUNITIES_SYNC_STATUS.write() = PinnedCommunitiesSyncStatus::Idle;
    failed_deltas().clear();
}

/// Get the total number of pinned communities
#[allow(dead_code)]
pub fn get_pinned_communities_count() -> usize {
    PINNED_COMMUNITIES.peek().data().peek().len()
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMUNITY: &str =
        "34550:63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a:my-community";

    fn tag(parts: &[&str]) -> Tag {
        Tag::parse(parts.iter().copied()).unwrap()
    }

    fn tags(parts: &[&[&str]]) -> Tags {
        parts.iter().map(|parts| tag(parts)).collect()
    }

    #[test]
    fn read_path_keeps_every_community_in_order_without_duplicates() {
        let other = "34550:63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a:other";
        let list = tags(&[
            &["alt", "Communities"],
            &["a", COMMUNITY],
            &["a", other, "wss://relay.example"],
            &["a", COMMUNITY], // duplicate
            &["e", "not-a-community"],
            &["r", "wss://relay.example"],
        ]);
        assert_eq!(
            pinned_communities_from_tags(&list),
            vec![COMMUNITY.to_string(), other.to_string()]
        );
        assert!(pinned_communities_from_tags(&tags(&[])).is_empty());
    }

    #[test]
    fn an_unpin_matches_every_variant_of_the_coordinate_and_nothing_else() {
        let names = names_community(COMMUNITY);
        assert!(names(&tag(&["a", COMMUNITY])));
        assert!(names(&tag(&["a", COMMUNITY, "wss://relay.example"])));
        assert!(!names(&tag(&["e", COMMUNITY])));
        assert!(!names(&tag(&[
            "a",
            "30023:63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a:x"
        ])));
    }

    #[test]
    fn a_pin_is_the_bare_coordinate_tag() {
        assert_eq!(community_tag(COMMUNITY).to_vec(), vec!["a", COMMUNITY]);
    }

    #[test]
    fn only_community_coordinates_can_be_pinned() {
        assert_eq!(parse_community_a_tag(COMMUNITY).unwrap(), COMMUNITY);
        for bad in [
            "",
            "my-community",
            "30023:63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a:x",
            "34550:not-a-pubkey:x",
        ] {
            assert!(parse_community_a_tag(bad).is_err(), "{bad}");
        }
    }
}
