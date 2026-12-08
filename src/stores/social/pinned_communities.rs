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
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::replaceable_publish::{
    ListChange, ListMutation, ListSyncCell, ListSyncStatus, OptimisticList, OptimisticListSync,
};
use crate::stores::{auth_store, nostr_client};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use dioxus_stores::Store;
use nostr::nips::nip01::Coordinate;
use nostr_sdk::prelude::{Filter, Kind, PublicKey, Tag, Tags};

use super::community_store::KIND_COMMUNITY_DEFINITION;
use std::collections::HashSet;
use std::future::Future;

/// Store for pinned community a_tags with fine-grained reactivity
#[derive(Clone, Debug, Default, Store)]
pub struct PinnedCommunitiesStore {
    pub data: Vec<String>,
}
/// Global signal to track pinned community a_tags (current user's pins)
pub static PINNED_COMMUNITIES: GlobalSignal<Store<PinnedCommunitiesStore>> =
    Signal::global(|| Store::new(PinnedCommunitiesStore::default()));
/// Global signal to track pinned communities sync status
pub static PINNED_COMMUNITIES_SYNC_STATUS: GlobalSignal<ListSyncStatus> =
    Signal::global(|| ListSyncStatus::Idle);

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

/// The pinned-communities list as [`OptimisticListSync`] drives it.
struct CommunityPinList;

/// The list's bookkeeping for the shared sync.
static SYNC: ListSyncCell<String> = ListSyncCell::new();

type ListSync = OptimisticListSync<CommunityPinList>;

impl OptimisticList for CommunityPinList {
    type Entry = String;
    const KIND: Kind = Kind::Communities;
    const EVENT_TYPE: QueueEventType = QueueEventType::Community;
    const NAME: &'static str = "pinned-communities list";

    fn read() -> Vec<String> {
        PINNED_COMMUNITIES.peek().data().peek().clone()
    }
    fn write(pins: Vec<String>) {
        *PINNED_COMMUNITIES.peek().data().write() = pins;
    }
    fn set_status(status: ListSyncStatus) {
        *PINNED_COMMUNITIES_SYNC_STATUS.write() = status;
    }
    fn reload() -> impl Future<Output = Result<(), String>> {
        init_pinned_communities()
    }

    /// A pin removes nothing: a tag already naming the community is left
    /// exactly as it is, relay hint included. An unpin drops only the tags
    /// naming the community.
    fn mutation(change: &ListChange<String>) -> ListMutation {
        match change {
            ListChange::Add(a_tag) => ListMutation::add(community_tag(a_tag)),
            ListChange::Remove(a_tag) => ListMutation::remove_where(names_community(a_tag)),
        }
    }
    fn cell() -> &'static ListSyncCell<String> {
        &SYNC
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
    ListSync::apply(ListChange::Add(a_tag)).await
}

/// Unpin a community
///
/// # Arguments
/// * `a_tag` - The community coordinate, `34550:<pubkey>:<id>`
pub async fn unpin_community(a_tag: String) -> Result<(), String> {
    let a_tag = parse_community_a_tag(&a_tag)?;
    ListSync::apply(ListChange::Remove(a_tag)).await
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

/// Undo, in the signal, every change whose publish failed (they were undone
/// as they failed) and clear the failure.
#[allow(dead_code)]
pub fn rollback_pinned_communities() {
    ListSync::rollback()
}

/// Retry the changes whose publish failed, in order. Each is applied
/// optimistically again and undone again if it still fails; the changes
/// after a failing one stay queued for the next retry.
#[allow(dead_code)]
pub async fn retry_pinned_communities_publish() {
    ListSync::retry().await
}

/// Dismiss the failure: the failed changes stay undone and are forgotten.
#[allow(dead_code)]
pub fn dismiss_pinned_communities_error() {
    ListSync::dismiss()
}

/// Reset the in-memory list for the logout registry
/// (`stores::account_reset`): the list, the sync status and the failed
/// changes — a change that failed for the account being logged out must not
/// be retried, and so published, under the next account's key. The
/// kind-10004 event on the relays is untouched; the next login reloads it.
pub fn reset_pinned_communities() {
    *PINNED_COMMUNITIES.peek().data().write() = Vec::new();
    ListSync::dismiss()
}

/// Get the total number of pinned communities
#[allow(dead_code)]
pub fn get_pinned_communities_count() -> usize {
    PINNED_COMMUNITIES.peek().data().peek().len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::replaceable_publish::preview_mutation;
    use nostr::event::{EventBuilder, FinalizeEvent};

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

    /// What reaches the wire: the change, on the whole list — a relay hint
    /// on a kept pin and a tag this client does not read stay.
    #[test]
    fn a_change_reaches_the_wire_as_a_delta_on_the_whole_list() {
        let other = "34550:63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a:other";
        let base = EventBuilder::new(Kind::Communities, "")
            .tags(tags(&[
                &["alt", "Communities"],
                &["a", COMMUNITY, "wss://relay.example"],
                &["x", "not-read-by-this-client"],
            ]))
            .finalize(&nostr::key::Keys::generate())
            .unwrap();
        let added = preview_mutation(
            Some(&base),
            &CommunityPinList::mutation(&ListChange::Add(other.to_string())),
            None,
        );
        assert_eq!(
            added,
            tags(&[
                &["alt", "Communities"],
                &["a", COMMUNITY, "wss://relay.example"],
                &["x", "not-read-by-this-client"],
                &["a", other],
            ])
            .to_vec()
        );
        let removed = preview_mutation(
            Some(&base),
            &CommunityPinList::mutation(&ListChange::Remove(COMMUNITY.to_string())),
            None,
        );
        assert_eq!(
            removed,
            tags(&[&["alt", "Communities"], &["x", "not-read-by-this-client"]]).to_vec()
        );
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
