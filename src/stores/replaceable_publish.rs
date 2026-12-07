//! Verified publishing of replaceable and addressable events.
//!
//! A change to a replaceable list (mutes, blocks, follows, bookmarks, pins,
//! badges) replaces the whole event. Applying it to a stale or empty copy of
//! the list silently drops whatever the user — or another of their devices —
//! put there in between: an un-mute made from an empty base republished a
//! mute list with nothing in it. Every such mutation therefore goes through
//! [`publish_verified_replaceable`], which establishes the newest version of
//! the event first and refuses to publish from an unverified base.
//!
//! The base is resolved database-first, then with a bounded relay probe, and
//! the newest of the two wins. The rules, and what each one costs the user:
//!
//! | Probe result | Database | Decision |
//! |---|---|---|
//! | an event | — | verified: use the newest of the two |
//! | no event | none | verified empty: the list is new |
//! | no event | an event | **abort** — publishing would overwrite a list the relays no longer serve (deleted elsewhere, or a relay gap); retry when connectivity is back |
//! | failed | an event | publish from the database copy, recorded as *rebased* so a later sync can compare |
//! | failed | none | **abort** — nothing verifies what the list holds |
//!
//! The mutation itself is a delta ([`ListMutation`]): every tag the delta does
//! not name, and the `content`, are carried over verbatim from the base, so a
//! client that does not understand a tag cannot strip it. Mutations of the same
//! event are serialized through a per-event lock. Delivery is the publish
//! queue's; the returned id is the event that reaches relays.
//!
//! Two subtleties the rules above depend on:
//!
//! * The fetch facade reports an unanswered relay set as an empty result, so
//!   "verified empty" is only trusted while at least one READ relay is
//!   connected; otherwise the probe counts as failed.
//! * The lock ends at enqueue, but delivery is asynchronous. The event this
//!   helper last published for a key is remembered and treated as the newest
//!   version, so a second delta applied before the first is delivered builds on
//!   it instead of replacing it.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use dioxus::prelude::ReadableExt;
use nostr::prelude::*;

use super::nostr_client::{self, FetchProfile, FetchTarget};
use super::publish_queue::{self, types::QueueEventType};

/// A predicate over tags.
type TagPredicate = Box<dyn Fn(&Tag) -> bool + Send + Sync>;

/// A change applied to the newest version of a list event.
#[derive(Default)]
pub struct ListMutation {
    /// Tags to add. A tag already present is left as it is.
    add: Vec<Tag>,
    /// Tags to add only when no remaining tag matches the predicate — a
    /// bare `["p", key]` must not duplicate a `["p", key, relay, petname]`
    /// that is already there.
    add_unless: Vec<(Tag, TagPredicate)>,
    /// Predicates naming the tags to remove.
    remove: Vec<TagPredicate>,
}

impl ListMutation {
    pub fn add(tag: Tag) -> Self {
        Self {
            add: vec![tag],
            add_unless: Vec::new(),
            remove: Vec::new(),
        }
    }

    /// Add `tag` unless one of the remaining tags matches `unless`.
    pub fn add_tag_unless(
        tag: Tag,
        unless: impl Fn(&Tag) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self {
            add: Vec::new(),
            add_unless: vec![(tag, Box::new(unless))],
            remove: Vec::new(),
        }
    }

    pub fn and_add_tag_unless(
        mut self,
        tag: Tag,
        unless: impl Fn(&Tag) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.add_unless.push((tag, Box::new(unless)));
        self
    }

    pub fn add_all(tags: Vec<Tag>) -> Self {
        Self {
            add: tags,
            add_unless: Vec::new(),
            remove: Vec::new(),
        }
    }

    /// Remove every tag for which `predicate` holds.
    pub fn remove_where(predicate: impl Fn(&Tag) -> bool + Send + Sync + 'static) -> Self {
        Self {
            add: Vec::new(),
            add_unless: Vec::new(),
            remove: vec![Box::new(predicate)],
        }
    }

    pub fn and_remove_where(mut self, predicate: impl Fn(&Tag) -> bool + Send + Sync + 'static) -> Self {
        self.remove.push(Box::new(predicate));
        self
    }

}

/// Why a verified publish did not happen. Every variant is a reason to show
/// the user an error with a retry action; none of them publishes anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifiedPublishError {
    NotSignedIn,
    /// The newest version could not be established: the relay probe failed
    /// and there is no local copy to fall back on.
    FetchFailed(String),
    /// The relays hold no version of the event but the local database does.
    /// Publishing would overwrite a list whose current state is unknown.
    EmptyBaseWhileLocalDataExists,
    /// The event found is not validly signed by its author.
    InvalidBase(String),
    Sign(String),
}

impl std::fmt::Display for VerifiedPublishError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotSignedIn => write!(f, "Not signed in"),
            Self::FetchFailed(e) => write!(
                f,
                "Could not load the current list from your relays ({e}). Check your connection and try again."
            ),
            Self::EmptyBaseWhileLocalDataExists => write!(
                f,
                "Your relays no longer hold the current version of this list; nothing was changed. Try again shortly."
            ),
            Self::InvalidBase(e) => write!(f, "The current list failed verification ({e}); nothing was changed."),
            Self::Sign(e) => write!(f, "Failed to sign the updated list: {e}"),
        }
    }
}

/// The outcome of a verified publish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published {
    /// The event that will reach the relays: the newly published version, or
    /// the existing one when the mutation changed nothing.
    pub event_id: EventId,
    /// Whether a new version was published.
    pub changed: bool,
    /// The mutation was applied to a local copy because the relays could not
    /// be asked; a later sync should compare the result with the relays.
    pub rebased: bool,
    /// The tags of the resulting event, so callers can update their local
    /// view without fetching the event back.
    pub tags: Vec<Tag>,
}

/// What the base resolution established, before any mutation is applied.
#[derive(Debug)]
enum Base {
    /// The newest version, seen by the relays (and verified).
    Verified(Box<Event>),
    /// The relays and the database agree the event does not exist yet.
    VerifiedEmpty,
    /// The relay probe failed; this is the local copy.
    Unverified(Box<Event>),
}

/// The decision for a base, given the relay probe's outcome and the local
/// copy. Pure, so the rules above are unit-tested without a relay.
fn decide_base(
    relay: Result<Option<Event>, String>,
    database: Option<Event>,
) -> Result<Base, VerifiedPublishError> {
    match relay {
        Ok(Some(relay_event)) => {
            // The newest of the two: a lagging relay may answer with a copy
            // older than the one we published last.
            let newest = match database {
                Some(db_event) if db_event.created_at > relay_event.created_at => db_event,
                _ => relay_event,
            };
            newest
                .verify()
                .map_err(|e| VerifiedPublishError::InvalidBase(e.to_string()))?;
            Ok(Base::Verified(Box::new(newest)))
        }
        Ok(None) => match database {
            Some(_) => Err(VerifiedPublishError::EmptyBaseWhileLocalDataExists),
            None => Ok(Base::VerifiedEmpty),
        },
        Err(e) => match database {
            Some(db_event) => {
                db_event
                    .verify()
                    .map_err(|e| VerifiedPublishError::InvalidBase(e.to_string()))?;
                Ok(Base::Unverified(Box::new(db_event)))
            }
            None => Err(VerifiedPublishError::FetchFailed(e)),
        },
    }
}

/// The event after `mutation` is applied to `base`: its tags, its content
/// (carried over verbatim) and whether anything changed. An addressable
/// event with no base yet gets its `d` tag.
fn apply_mutation(
    base: Option<&Event>,
    mutation: &ListMutation,
    d_tag: Option<&str>,
) -> (Vec<Tag>, String, bool) {
    let original: Vec<Tag> = base.map(|event| event.tags.clone().to_vec()).unwrap_or_default();
    let mut tags: Vec<Tag> = original
        .iter()
        .filter(|tag| !mutation.remove.iter().any(|predicate| predicate(tag)))
        .cloned()
        .collect();
    for tag in &mutation.add {
        if !tags.contains(tag) {
            tags.push(tag.clone());
        }
    }
    for (tag, unless) in &mutation.add_unless {
        if !tags.iter().any(unless) && !tags.contains(tag) {
            tags.push(tag.clone());
        }
    }
    if base.is_none() {
        if let Some(d) = d_tag {
            tags.insert(0, Tag::identifier(d));
        }
    }
    let content = base.map(|event| event.content.clone()).unwrap_or_default();
    let changed = tags != original;
    (tags, content, changed)
}

/// The event this helper last published per event key. Delivery is the
/// queue's and asynchronous, so the database probe of a follow-up mutation
/// may not see it yet; without this, two deltas applied in quick succession
/// would each build on the same base and the second would replace the first.
static LAST_PUBLISHED: LazyLock<std::sync::Mutex<HashMap<String, Event>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

fn last_published(key: &str) -> Option<Event> {
    LAST_PUBLISHED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(key)
        .cloned()
}

fn remember_published(key: &str, event: &Event) {
    LAST_PUBLISHED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key.to_string(), event.clone());
}

/// Per-event mutation locks: mutations of the same event are serialized.
static MUTATION_LOCKS: LazyLock<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

fn lock_for(key: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut locks = MUTATION_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks.entry(key.to_string()).or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))).clone()
}

/// How many READ-capability relays are currently connected.
async fn connected_read_relays(client: &nostr_sdk::client::Client) -> usize {
    use nostr_sdk::relay::{RelayCapabilities, RelayStatus};
    client
        .relays()
        .with_capabilities(RelayCapabilities::READ)
        .await
        .values()
        .filter(|relay| relay.status() == RelayStatus::Connected)
        .count()
}

fn event_key(pubkey: &PublicKey, kind: Kind, d_tag: Option<&str>) -> String {
    format!("{}:{}:{}", pubkey.to_hex(), kind.as_u16(), d_tag.unwrap_or(""))
}

/// Rebased mutations awaiting comparison with the relays: event key → the
/// tags the mutation added, which a newer remote version may not carry.
static REBASED_MUTATIONS: LazyLock<std::sync::Mutex<HashMap<String, Vec<String>>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

fn record_rebase(key: &str, added: &[Tag]) {
    let added: Vec<String> = added
        .iter()
        .map(|tag| tag.as_slice().join("\u{1f}"))
        .collect();
    if added.is_empty() {
        return;
    }
    REBASED_MUTATIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key.to_string(), added);
}

fn tag_key(tag: &Tag) -> String {
    tag.as_slice().join("\u{1f}")
}

/// A change that did not survive a rebase: the relays hold a newer version of
/// the event that does not carry it, so another device published over it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebaseConflict {
    pub kind: Kind,
    pub d_tag: Option<String>,
    /// The tags the user's change added, missing from the relays' version.
    pub lost_tags: Vec<Tag>,
}

/// Compare mutations that were applied to an unverified local copy against
/// the relays' version — the "next sync" of the module docs.
///
/// Runs only once nothing is queued for delivery (an undelivered change would
/// otherwise look lost). For every pending event the newest remote version
/// is fetched; a tag the mutation added that the remote version lacks means
/// another device published a newer version without it. Pending entries that
/// cannot be checked yet (offline, still queued) stay pending.
pub async fn reconcile_rebased_mutations() -> Vec<RebaseConflict> {
    let pending: Vec<(String, Vec<String>)> = {
        let map = REBASED_MUTATIONS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    };
    if pending.is_empty() {
        return Vec::new();
    }
    // Changes still queued for delivery are not lost yet.
    if publish_queue::pending_count() > 0 {
        log::debug!(
            "Rebase check deferred: {} events still queued",
            publish_queue::pending_count()
        );
        return Vec::new();
    }
    let Some(client) = nostr_client::get_client() else {
        return Vec::new();
    };
    let Some(current) = current_pubkey() else {
        return Vec::new();
    };
    let mut conflicts = Vec::new();
    for (key, added) in pending {
        // Only an entry this account recorded is checked. The key names the
        // account that recorded it; comparing another account's tags against
        // this account's event would report a false conflict and delete that
        // account's pending check.
        let RebaseEntry::Check {
            pubkey,
            kind,
            d_tag,
        } = classify_rebase_entry(&key, current)
        else {
            log::debug!("Dropping pending rebase check for {key}");
            REBASED_MUTATIONS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&key);
            continue;
        };
        let mut filter = Filter::new().author(pubkey).kind(kind).limit(1);
        if let Some(d) = &d_tag {
            filter = filter.identifier(d.as_str());
        }
        match nostr_client::fetch_with_client(
            &client,
            FetchTarget::Auto(vec![filter]),
            FetchProfile::Std,
        )
        .await
        {
            Ok(events) => {
                let newest = events.into_iter().max_by_key(|event| event.created_at);
                let remote: Vec<String> = newest
                    .as_ref()
                    .map(|event| event.tags.iter().map(tag_key).collect())
                    .unwrap_or_default();
                let lost: Vec<Tag> = added
                    .iter()
                    .filter(|added| !remote.contains(added))
                    .filter_map(|added| Tag::parse(added.split('\u{1f}')).ok())
                    .collect();
                // Nothing on the relays at all is inconclusive, not a conflict.
                if newest.is_some() && !lost.is_empty() {
                    log::warn!(
                        "Change to kind {} {} did not survive: a newer version is on the relays",
                        kind.as_u16(),
                        d_tag.as_deref().unwrap_or("")
                    );
                    conflicts.push(RebaseConflict {
                        kind,
                        d_tag: d_tag.clone(),
                        lost_tags: lost,
                    });
                }
                if newest.is_some() {
                    REBASED_MUTATIONS
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .remove(&key);
                }
            }
            Err(e) => log::debug!("Rebase check for {key} deferred: {e}"),
        }
    }
    conflicts
}

fn current_pubkey() -> Option<PublicKey> {
    crate::stores::auth_store::get_pubkey()
        .and_then(|pubkey| crate::utils::nip19::normalize_pubkey(&pubkey).ok())
        .and_then(|hex| PublicKey::parse(&hex).ok())
}

/// Inverse of [`event_key`]: the account that owns the event, its kind and
/// its `d` tag.
fn parse_event_key(key: &str) -> Option<(PublicKey, Kind, Option<String>)> {
    let mut parts = key.splitn(3, ':');
    let pubkey = parts.next()?;
    let kind: u16 = parts.next()?.parse().ok()?;
    let d_tag = parts.next()?;
    if pubkey.len() != 64 || !pubkey.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some((
        PublicKey::from_hex(pubkey).ok()?,
        Kind::from(kind),
        (!d_tag.is_empty()).then(|| d_tag.to_string()),
    ))
}

/// What [`reconcile_rebased_mutations`] does with one pending entry.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RebaseEntry {
    /// Compare against the newest remote version of this account's event.
    Check {
        pubkey: PublicKey,
        kind: Kind,
        d_tag: Option<String>,
    },
    /// Forget the entry: its key is unreadable, or another account recorded
    /// it. An entry is never reinterpreted under the signed-in account.
    Drop,
}

fn classify_rebase_entry(key: &str, current: PublicKey) -> RebaseEntry {
    match parse_event_key(key) {
        Some((pubkey, kind, d_tag)) if pubkey == current => RebaseEntry::Check { pubkey, kind, d_tag },
        _ => RebaseEntry::Drop,
    }
}

/// Reset the account-scoped bookkeeping: the rebased-mutation queue, the
/// remembered published events (base resolution) and the per-event mutation
/// locks. `stores::account_reset` calls it on logout, so one account's
/// undelivered changes can neither be reconciled nor resolve a base under the
/// next account.
pub fn clear_account_state() {
    *REBASED_MUTATIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = HashMap::new();
    *LAST_PUBLISHED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = HashMap::new();
    *MUTATION_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = HashMap::new();
}

/// Hooks for the `account_reset` registry contract test: seed every map the
/// reset clears, and report whether all are empty.
#[cfg(test)]
pub(crate) mod account_state_test_hooks {
    use super::*;

    pub(crate) fn seed() {
        let keys = Keys::generate();
        let key = event_key(&keys.public_key(), Kind::MuteList, None);
        REBASED_MUTATIONS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key.clone(), vec!["t\u{1f}seed".to_string()]);
        let event = EventBuilder::new(Kind::MuteList, "")
            .finalize(&keys)
            .expect("signs");
        LAST_PUBLISHED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key.clone(), event);
        MUTATION_LOCKS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, Arc::new(tokio::sync::Mutex::new(())));
    }

    pub(crate) fn is_empty() -> bool {
        let rebased = REBASED_MUTATIONS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let published = LAST_PUBLISHED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let locks = MUTATION_LOCKS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        rebased.is_empty() && published.is_empty() && locks.is_empty()
    }
}


/// Publish a change to the user's replaceable (`d_tag == None`) or
/// addressable (`d_tag == Some`) event of `kind`, applied to the newest
/// version of that event. See the module docs for the base rules.
pub async fn publish_verified_replaceable(
    kind: Kind,
    d_tag: Option<String>,
    mutation: ListMutation,
    event_type: QueueEventType,
) -> Result<Published, VerifiedPublishError> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err(VerifiedPublishError::NotSignedIn);
    }
    let client = nostr_client::get_client().ok_or(VerifiedPublishError::NotSignedIn)?;
    let pubkey_hex = crate::stores::auth_store::get_pubkey()
        .and_then(|pubkey| crate::utils::nip19::normalize_pubkey(&pubkey).ok())
        .ok_or(VerifiedPublishError::NotSignedIn)?;
    let pubkey = PublicKey::parse(&pubkey_hex).map_err(|_| VerifiedPublishError::NotSignedIn)?;

    let key = event_key(&pubkey, kind, d_tag.as_deref());
    let serialization_lock = lock_for(&key);
    let _serialization = serialization_lock.lock().await;

    let mut filter = Filter::new().author(pubkey).kind(kind).limit(1);
    if let Some(d) = &d_tag {
        filter = filter.identifier(d.as_str());
    }
    let mut database = client
        .database()
        .query(filter.clone())
        .await
        .ok()
        .and_then(|events| events.into_iter().max_by_key(|event| event.created_at));
    if let Some(published) = last_published(&key) {
        if database.as_ref().map(|db| published.created_at > db.created_at).unwrap_or(true) {
            database = Some(published);
        }
    }
    let connected_read_relays = connected_read_relays(&client).await;
    let relay = match nostr_client::fetch_with_client(
        &client,
        FetchTarget::Auto(vec![filter]),
        FetchProfile::Fast,
    )
    .await
    {
        // An empty answer only means "no such event" when a relay was there
        // to give it.
        Ok(events) if events.is_empty() && connected_read_relays == 0 => {
            Err("No relay connected to verify the current list".to_string())
        }
        Ok(events) => Ok(events.into_iter().max_by_key(|event| event.created_at)),
        Err(e) => Err(e.to_string()),
    };
    let base = decide_base(relay, database)?;
    let rebased = matches!(base, Base::Unverified(_));
    let base_event: Option<Event> = match &base {
        Base::Verified(event) | Base::Unverified(event) => Some((**event).clone()),
        Base::VerifiedEmpty => None,
    };

    let (tags, content, changed) = apply_mutation(base_event.as_ref(), &mutation, d_tag.as_deref());
    if !changed {
        if let Some(event) = &base_event {
            log::info!("Replaceable event {} already in the requested state", event.id);
            return Ok(Published {
                event_id: event.id,
                changed: false,
                rebased,
                tags,
            });
        }
    }
    if rebased {
        let mut added: Vec<Tag> = mutation.add.clone();
        added.extend(mutation.add_unless.iter().map(|(tag, _)| tag.clone()));
        record_rebase(&key, &added);
    }

    let builder = EventBuilder::new(kind, content).tags(tags.clone());
    let event = publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(VerifiedPublishError::Sign)?;
    remember_published(&key, &event);
    let event_id = publish_queue::enqueue_and_return_id(event, event_type, None, HashMap::new()).await;
    log::info!(
        "Published {} {} (rebased: {rebased})",
        kind.as_u16(),
        event_id
    );
    Ok(Published {
        event_id,
        changed: true,
        rebased,
        tags,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    fn signed(kind: Kind, content: &str, tags: Vec<Vec<&str>>, at: u64) -> Event {
        let keys = Keys::generate();
        let tags: Vec<Tag> = tags
            .iter()
            .map(|t| Tag::parse(t.iter().copied()).unwrap())
            .collect();
        EventBuilder::new(kind, content)
            .tags(tags)
            .custom_created_at(Timestamp::from(at))
            .finalize(&keys)
            .unwrap()
    }

    fn e_tag(id: u8) -> Tag {
        Tag::parse(["e", &EventId::from_slice(&[id; 32]).unwrap().to_hex()]).unwrap()
    }

    #[test]
    fn apply_carries_unknown_tags_and_content_verbatim() {
        let base = signed(
            Kind::MuteList,
            "private-mutes-ciphertext",
            vec![vec!["e", &"aa".repeat(32)], vec!["t", "spam"], vec!["client-tag", "x"]],
            10,
        );
        let (tags, content, changed) =
            apply_mutation(Some(&base), &ListMutation::add(e_tag(1)), None);
        assert!(changed);
        assert_eq!(content, "private-mutes-ciphertext");
        let kinds: Vec<&str> = tags.iter().map(|t| t.kind()).collect();
        assert_eq!(kinds, vec!["e", "t", "client-tag", "e"]);
    }

    #[test]
    fn apply_is_a_no_op_when_the_tag_is_already_present() {
        let id = EventId::from_slice(&[7u8; 32]).unwrap();
        let base = signed(Kind::MuteList, "", vec![vec!["e", &id.to_hex()]], 10);
        let (tags, _, changed) = apply_mutation(
            Some(&base),
            &ListMutation::add(Tag::parse(["e", &id.to_hex()]).unwrap()),
            None,
        );
        assert!(!changed);
        assert_eq!(tags.len(), 1);
    }

    #[test]
    fn apply_removes_only_matching_tags() {
        let keep = EventId::from_slice(&[1u8; 32]).unwrap();
        let drop = EventId::from_slice(&[2u8; 32]).unwrap();
        let base = signed(
            Kind::MuteList,
            "",
            vec![vec!["e", &keep.to_hex()], vec!["e", &drop.to_hex()], vec!["p", &"bb".repeat(32)]],
            10,
        );
        let (tags, _, changed) = apply_mutation(
            Some(&base),
            &ListMutation::remove_where(move |t| {
                t.kind() == "e" && t.content() == Some(drop.to_hex().as_str())
            }),
            None,
        );
        assert!(changed);
        assert_eq!(tags.len(), 2);
        assert!(tags.iter().any(|t| t.content() == Some(keep.to_hex().as_str())));
    }

    #[test]
    fn conditional_add_does_not_duplicate_an_enriched_entry() {
        let pk = "bb".repeat(32);
        let base = signed(
            Kind::ContactList,
            "",
            vec![vec!["p", &pk, "wss://relay.example", "alice"]],
            10,
        );
        let target = PublicKey::from_hex(&pk).unwrap();
        let names = move |t: &Tag| {
            t.kind() == "p" && t.content().and_then(|c| PublicKey::parse(c).ok()) == Some(target)
        };
        let (tags, _, changed) = apply_mutation(
            Some(&base),
            &ListMutation::add_tag_unless(Tag::public_key(target), names),
            None,
        );
        assert!(!changed, "an enriched p tag for the key is already there");
        assert_eq!(tags.len(), 1);

        // A different key is added.
        let other = Keys::generate().public_key();
        let other_hex = other.to_hex();
        let names_other = move |t: &Tag| {
            t.kind() == "p"
                && t.content().and_then(|c| PublicKey::parse(c).ok()) == Some(other)
        };
        let (tags, _, changed) = apply_mutation(
            Some(&base),
            &ListMutation::add_tag_unless(Tag::public_key(other), names_other),
            None,
        );
        assert!(changed);
        assert_eq!(tags.len(), 2);
        let _ = other_hex;
    }

    #[test]
    fn apply_on_an_empty_base_creates_the_d_tag_for_addressable_events() {
        let (tags, content, changed) =
            apply_mutation(None, &ListMutation::add(e_tag(3)), Some("my-set"));
        assert!(changed);
        assert!(content.is_empty());
        assert_eq!(tags[0].kind(), "d");
        assert_eq!(tags[0].content(), Some("my-set"));
        // Replaceable events get no d tag.
        let (tags, _, _) = apply_mutation(None, &ListMutation::add(e_tag(3)), None);
        assert_eq!(tags.len(), 1);
    }

    #[test]
    fn base_rules_fail_closed() {
        let db = signed(Kind::MuteList, "", vec![vec!["t", "spam"]], 10);
        let pk = |at: u64| signed(Kind::MuteList, "", vec![], at);

        // Relay has it: the newest of the two wins.
        let base = decide_base(Ok(Some(pk(5))), Some(db.clone())).unwrap();
        assert!(matches!(base, Base::Verified(e) if e.tags.len() == 1));
        let base = decide_base(Ok(Some(pk(20))), Some(db.clone())).unwrap();
        assert!(matches!(base, Base::Verified(e) if e.tags.is_empty()));

        // Nobody has it: verified empty.
        assert!(matches!(decide_base(Ok(None), None).unwrap(), Base::VerifiedEmpty));

        // Relays empty, database not: abort.
        assert_eq!(
            decide_base(Ok(None), Some(db.clone())).unwrap_err(),
            VerifiedPublishError::EmptyBaseWhileLocalDataExists
        );

        // Probe failed: fall back to the database copy, or abort without one.
        assert!(matches!(
            decide_base(Err("offline".into()), Some(db.clone())).unwrap(),
            Base::Unverified(_)
        ));
        assert!(matches!(
            decide_base(Err("offline".into()), None).unwrap_err(),
            VerifiedPublishError::FetchFailed(_)
        ));
    }

    #[test]
    fn event_keys_round_trip() {
        let pubkey = Keys::generate().public_key();
        assert_eq!(
            parse_event_key(&event_key(&pubkey, Kind::MuteList, None)),
            Some((pubkey, Kind::MuteList, None))
        );
        assert_eq!(
            parse_event_key(&event_key(&pubkey, Kind::Custom(30001), Some("bookmarks"))),
            Some((pubkey, Kind::Custom(30001), Some("bookmarks".to_string())))
        );
        assert_eq!(parse_event_key("not-a-key"), None);
    }

    #[test]
    fn rebase_checks_are_scoped_to_the_account_that_recorded_them() {
        let mine = Keys::generate().public_key();
        let other = Keys::generate().public_key();
        let own = event_key(&mine, Kind::MuteList, None);
        assert_eq!(
            classify_rebase_entry(&own, mine),
            RebaseEntry::Check {
                pubkey: mine,
                kind: Kind::MuteList,
                d_tag: None,
            }
        );
        // An entry another account recorded is dropped, never reinterpreted
        // under the signed-in account.
        let foreign = event_key(&other, Kind::Custom(30001), Some("bookmarks"));
        assert_eq!(classify_rebase_entry(&foreign, mine), RebaseEntry::Drop);
        assert_eq!(classify_rebase_entry("not-a-key", mine), RebaseEntry::Drop);
    }

    #[test]
    fn a_base_that_fails_verification_is_refused() {
        let keys = Keys::generate();
        let mut forged = EventBuilder::new(Kind::MuteList, "x").finalize(&keys).unwrap();
        forged.content = "tampered".into();
        assert!(matches!(
            decide_base(Ok(Some(forged)), None).unwrap_err(),
            VerifiedPublishError::InvalidBase(_)
        ));
    }
}
