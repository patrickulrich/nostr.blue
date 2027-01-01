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
use std::future::Future;
use std::marker::PhantomData;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use dioxus::prelude::ReadableExt;
use nostr::prelude::*;

use super::nostr_client::{self, FetchProfile, FetchTarget};
use super::publish_queue::{
    self,
    types::{PublishQueueStoreStoreExt, QueueEventStatus, QueueEventType, QueuedEvent},
};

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
    /// The event was enqueued in the publish queue but failed delivery or timed out.
    DeliveryFailed(String),
    /// The active account session changed (logout or account switch) mid-operation.
    SessionChanged,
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
            Self::DeliveryFailed(e) => write!(f, "Failed to deliver updated list to relays: {e}"),
            Self::SessionChanged => write!(
                f,
                "Account session changed before the list update could be published."
            ),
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
pub(crate) fn apply_mutation(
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
    if base.is_none()
        && let Some(d) = d_tag
        && !tags.iter().any(|t| t.kind() == "d")
    {
        tags.insert(0, Tag::identifier(d));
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

/// Remove a remembered `LAST_PUBLISHED` entry when its queued publish fails
/// terminally (rejected by relays or retries exhausted), preventing rolled-back
/// mutations from resurrecting as the base of subsequent list updates (`E8`).
pub(crate) fn forget_failed_publish(event_id_hex: &str) {
    let mut map = LAST_PUBLISHED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.retain(|_, ev| ev.id.to_hex() != event_id_hex);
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

/// Optional overrides for [`publish_verified_replaceable_with_options`].
///
/// Specialty relays with strict kind/tag allowlists (for example, kind-30078
/// labeled application lists on `wss://relay.wavefunc.live`) require extra
/// filter tags on base probes and explicit targeted read/write relays.
#[derive(Clone, Debug, Default)]
pub struct ReplaceablePublishOptions {
    /// Additional single-letter filter tags applied when probing relays for
    /// the newest base (e.g. `('l', "wavefunc_user_favourite_list")`).
    pub extra_filter_tags: Vec<(SingleLetterTag, String)>,
    /// Extra specialty relay URLs probed alongside the `READ` pool during base
    /// verification and later rebase reconciliation.
    pub extra_probe_relays: Vec<String>,
    /// Explicit publish target relays passed to `publish_queue`. `None` uses
    /// the default `WRITE` broadcast path.
    pub target_relays: Option<Vec<String>>,
    /// When `target_relays` is `Some(_)`, allow the publish queue's write
    /// fallback if targeted relays are unreachable.
    pub allow_write_fallback: bool,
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

/// How many of `relay_urls` are currently connected in the pool.
async fn connected_target_relays(
    client: &nostr_sdk::client::Client,
    relay_urls: &[String],
) -> usize {
    use nostr_sdk::relay::RelayStatus;
    if relay_urls.is_empty() {
        return 0;
    }
    let pool = client.relays().all().await;
    relay_urls
        .iter()
        .filter_map(|u| RelayUrl::parse(u).ok())
        .filter(|parsed| {
            pool.get(parsed)
                .is_some_and(|relay| relay.status() == RelayStatus::Connected)
        })
        .count()
}

/// Apply `extra_filter_tags` to a relay probe filter.
fn apply_extra_filter_tags(
    mut filter: Filter,
    extra_filter_tags: &[(SingleLetterTag, String)],
) -> Filter {
    for (tag, value) in extra_filter_tags {
        filter = filter.custom_tag(*tag, value.clone());
    }
    filter
}

fn event_key(pubkey: &PublicKey, kind: Kind, d_tag: Option<&str>) -> String {
    format!("{}:{}:{}", pubkey.to_hex(), kind.as_u16(), d_tag.unwrap_or(""))
}

/// One pending rebased mutation record awaiting remote comparison.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct RebasedMutationRecord {
    added: Vec<String>,
    extra_filter_tags: Vec<(SingleLetterTag, String)>,
    extra_probe_relays: Vec<String>,
}

/// Rebased mutations awaiting comparison with the relays: event key → the
/// tags the mutation added (plus any specialty filter/relay hints), which a
/// newer remote version may not carry.
static REBASED_MUTATIONS: LazyLock<std::sync::Mutex<HashMap<String, RebasedMutationRecord>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

fn record_rebase(key: &str, added: &[Tag], remove: &[TagPredicate]) {
    record_rebase_with_options(key, added, remove, &[], &[]);
}

fn record_rebase_with_options(
    key: &str,
    added: &[Tag],
    remove: &[TagPredicate],
    extra_filter_tags: &[(SingleLetterTag, String)],
    extra_probe_relays: &[String],
) {
    let mut map = REBASED_MUTATIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let entry = map.entry(key.to_string()).or_default();
    if !extra_filter_tags.is_empty() {
        entry.extra_filter_tags = extra_filter_tags.to_vec();
    }
    if !extra_probe_relays.is_empty() {
        entry.extra_probe_relays = extra_probe_relays.to_vec();
    }
    if !remove.is_empty() {
        entry.added.retain(|existing| {
            Tag::parse(existing.split('\u{1f}'))
                .map(|tag| !remove.iter().any(|predicate| predicate(&tag)))
                .unwrap_or(true)
        });
    }
    for tag in added {
        let encoded = tag_key(tag);
        if !entry.added.contains(&encoded) {
            entry.added.push(encoded);
        }
    }
    if entry.added.is_empty() {
        map.remove(key);
    }
}

fn tag_key(tag: &Tag) -> String {
    tag.as_slice().join("\u{1f}")
}

fn find_missing_rebased_tags(added: &[String], remote_keys: &[String]) -> Vec<Tag> {
    added
        .iter()
        .filter(|entry| !remote_keys.contains(entry))
        .filter_map(|entry| Tag::parse(entry.split('\u{1f}')).ok())
        .collect()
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
    let pending: Vec<(String, RebasedMutationRecord)> = {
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
    let session_gen = crate::stores::auth_store::session_generation();
    let Some(client) = nostr_client::get_client() else {
        return Vec::new();
    };
    let Some(current) = current_pubkey() else {
        return Vec::new();
    };
    let mut conflicts = Vec::new();
    for (key, record) in pending {
        let added = record.added;
        if !crate::stores::auth_store::session_current(session_gen) {
            return conflicts;
        }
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
        filter = apply_extra_filter_tags(filter, &record.extra_filter_tags);

        let fetch_res = if record.extra_probe_relays.is_empty() {
            nostr_client::fetch_with_client(
                &client,
                FetchTarget::Auto(vec![filter]),
                FetchProfile::Std,
            )
            .await
            .map_err(|e| e.to_string())
        } else {
            let radio_key = crate::services::admission_policy::relay_key(
                crate::stores::relay::specialty_urls::RADIO,
            );
            if record.extra_probe_relays.iter().any(|u| {
                crate::services::admission_policy::relay_key(u) == radio_key
            }) {
                crate::stores::relay::ensure_radio_relay_connected(&client).await;
            }
            let targets: Vec<(RelayUrl, Vec<Filter>)> = record
                .extra_probe_relays
                .iter()
                .filter_map(|u| RelayUrl::parse(u).ok())
                .map(|url| (url, vec![filter.clone()]))
                .collect();
            let is_e2e = crate::stores::relay::e2e_override::active_e2e_relay().is_some();
            let targeted_fut = async {
                if targets.is_empty() {
                    return Ok(Vec::new());
                }
                nostr_client::fetch_with_client(
                    &client,
                    FetchTarget::Targeted(targets),
                    FetchProfile::Std,
                )
                .await
                .map_err(|e| e.to_string())
            };
            let auto_fut = async {
                if is_e2e {
                    return Ok(Vec::new());
                }
                nostr_client::fetch_with_client(
                    &client,
                    FetchTarget::Auto(vec![filter.clone()]),
                    FetchProfile::Ui,
                )
                .await
                .map_err(|e| e.to_string())
            };
            let (t_res, a_res) = futures::future::join(targeted_fut, auto_fut).await;
            if t_res.is_err() && a_res.is_err() {
                Err(t_res
                    .err()
                    .or_else(|| a_res.err())
                    .unwrap_or_else(|| "Relay probe failed".to_string()))
            } else {
                let mut combined = t_res.unwrap_or_default();
                combined.extend(a_res.unwrap_or_default());
                Ok(combined)
            }
        };
        match fetch_res {
            Ok(events) => {
                if !crate::stores::auth_store::session_current(session_gen) {
                    return conflicts;
                }
                let newest = events.into_iter().max_by_key(|event| event.created_at);
                let Some(newest_event) = newest else {
                    // Nothing on the relays at all is inconclusive, not a conflict.
                    continue;
                };
                let mut remote: Vec<String> = newest_event.tags.iter().map(tag_key).collect();
                let missing_public = added.iter().any(|entry| !remote.contains(entry));
                if missing_public && !newest_event.content.trim().is_empty() {
                    match crate::utils::list_encryption::decrypt_private_tags(&newest_event).await {
                        Ok(private_tags) => {
                            if !crate::stores::auth_store::session_current(session_gen) {
                                return conflicts;
                            }
                            remote.extend(private_tags.iter().map(tag_key));
                        }
                        Err(e) => {
                            log::debug!(
                                "Rebase check for {key} deferred (could not decrypt private tags): {e}"
                            );
                            continue;
                        }
                    }
                }
                let lost = find_missing_rebased_tags(&added, &remote);
                if !lost.is_empty() {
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
                REBASED_MUTATIONS
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&key);
            }
            Err(e) => log::debug!("Rebase check for {key} deferred: {e}"),
        }
    }
    conflicts
}

fn current_pubkey() -> Option<PublicKey> {
    crate::stores::auth_store::get_pubkey()
        .and_then(|pubkey| crate::utils::nips::nip19::normalize_pubkey(&pubkey).ok())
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
#[cfg(any(test, feature = "test-support"))]
pub mod account_state_test_hooks {
    use super::*;

    pub fn seed() {
        let keys = Keys::generate();
        let key = event_key(&keys.public_key(), Kind::MuteList, None);
        REBASED_MUTATIONS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                key.clone(),
                RebasedMutationRecord {
                    added: vec!["t\u{1f}seed".to_string()],
                    ..Default::default()
                },
            );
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

    pub fn is_empty() -> bool {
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
    publish_verified_replaceable_with_options(
        kind,
        d_tag,
        mutation,
        event_type,
        ReplaceablePublishOptions::default(),
    )
    .await
}

/// Variant of [`publish_verified_replaceable`] accepting specialty relay and
/// filter-tag options (for example, kind-30078 lists hosted on strict specialty
/// relays that require `#l` on base probes and explicit write routing).
pub async fn publish_verified_replaceable_with_options(
    kind: Kind,
    d_tag: Option<String>,
    mutation: ListMutation,
    event_type: QueueEventType,
    options: ReplaceablePublishOptions,
) -> Result<Published, VerifiedPublishError> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err(VerifiedPublishError::NotSignedIn);
    }
    let session_gen = crate::stores::auth_store::session_generation();
    let client = nostr_client::get_client().ok_or(VerifiedPublishError::NotSignedIn)?;
    let pubkey_hex = crate::stores::auth_store::get_pubkey()
        .and_then(|pubkey| crate::utils::nips::nip19::normalize_pubkey(&pubkey).ok())
        .ok_or(VerifiedPublishError::NotSignedIn)?;
    let pubkey = PublicKey::parse(&pubkey_hex).map_err(|_| VerifiedPublishError::NotSignedIn)?;

    let key = event_key(&pubkey, kind, d_tag.as_deref());
    let serialization_lock = lock_for(&key);
    let _serialization = serialization_lock.lock().await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err(VerifiedPublishError::SessionChanged);
    }

    let mut db_filter = Filter::new().author(pubkey).kind(kind).limit(1);
    if let Some(d) = &d_tag {
        db_filter = db_filter.identifier(d.as_str());
    }
    let relay_filter = apply_extra_filter_tags(db_filter.clone(), &options.extra_filter_tags);

    let mut database = client
        .database()
        .query(db_filter)
        .await
        .ok()
        .and_then(|events| events.into_iter().max_by_key(|event| event.created_at));
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err(VerifiedPublishError::SessionChanged);
    }
    if let Some(published) = last_published(&key)
        && database.as_ref().map(|db| published.created_at > db.created_at).unwrap_or(true) {
            database = Some(published);
        }
    let pending_in_queue = database.as_ref().is_some_and(|db| {
        still_queued(
            &publish_queue::PUBLISH_QUEUE.resolve().events().read(),
            &db.id.to_hex(),
        )
    });
    let connected_read = connected_read_relays(&client).await;
    let connected_extra = connected_target_relays(&client, &options.extra_probe_relays).await;
    let relay = if connected_read == 0 && connected_extra == 0 {
        Err("No relay connected to verify the current list".to_string())
    } else if options.extra_probe_relays.is_empty() {
        match nostr_client::fetch_newest_with_quorum(&client, relay_filter, Duration::from_secs(5))
            .await
        {
            Ok(Some(event)) => Ok(Some(event)),
            Ok(None) if pending_in_queue => {
                // Mutation 1 is still pending delivery in PUBLISH_QUEUE — treat
                // the local pending copy as our base rather than self-aborting.
                Err("Previous update still pending delivery in publish queue".to_string())
            }
            Ok(None) => Ok(None),
            Err(e) => Err(e),
        }
    } else {
        let targets: Vec<(RelayUrl, Vec<Filter>)> = options
            .extra_probe_relays
            .iter()
            .filter_map(|u| RelayUrl::parse(u).ok())
            .map(|url| (url, vec![relay_filter.clone()]))
            .collect();
        let has_targeted = !targets.is_empty();
        let is_e2e = crate::stores::relay::e2e_override::active_e2e_relay().is_some();
        let run_read_quorum = connected_read > 0 && (!is_e2e || !has_targeted);

        let targeted_fut = async {
            if !has_targeted {
                return Ok(None);
            }
            nostr_client::fetch_with_client(
                &client,
                FetchTarget::Targeted(targets),
                FetchProfile::Ui,
            )
            .await
            .map(|events| events.into_iter().max_by_key(|e| e.created_at))
            .map_err(|e| e.to_string())
        };
        let quorum_fut = async {
            if !run_read_quorum {
                return Ok(None);
            }
            nostr_client::fetch_newest_with_quorum(
                &client,
                relay_filter.clone(),
                Duration::from_secs(5),
            )
            .await
        };
        let (targeted_res, quorum_res) = futures::future::join(targeted_fut, quorum_fut).await;
        let any_ok = (has_targeted && targeted_res.is_ok()) || (run_read_quorum && quorum_res.is_ok());
        if !any_ok {
            Err(targeted_res
                .err()
                .or_else(|| quorum_res.err())
                .unwrap_or_else(|| "Relay probe failed".to_string()))
        } else {
            let newest = [
                targeted_res.ok().flatten(),
                quorum_res.ok().flatten(),
            ]
            .into_iter()
            .flatten()
            .max_by_key(|e| e.created_at);
            match newest {
                Some(ev) => Ok(Some(ev)),
                None if pending_in_queue => {
                    Err("Previous update still pending delivery in publish queue".to_string())
                }
                None => Ok(None),
            }
        }
    };
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err(VerifiedPublishError::SessionChanged);
    }
    let base = decide_base(relay, database)?;
    let rebased = matches!(base, Base::Unverified(_));
    let base_event: Option<Event> = match &base {
        Base::Verified(event) | Base::Unverified(event) => Some((**event).clone()),
        Base::VerifiedEmpty => None,
    };
    if let Some(ref base_ev) = base_event {
        crate::stores::list_backup_guard::observe_inbound_event(base_ev, None);
    }

    let (tags, content, changed) = apply_mutation(base_event.as_ref(), &mutation, d_tag.as_deref());
    if !changed
        && let Some(event) = &base_event {
            log::info!("Replaceable event {} already in the requested state", event.id);
            return Ok(Published {
                event_id: event.id,
                changed: false,
                rebased,
                tags,
            });
        }

    let now_ts = Timestamp::from(crate::platform::timestamp::now_secs());
    let next_ts = base_event
        .as_ref()
        .map(|b| now_ts.max(b.created_at + 1))
        .unwrap_or(now_ts);
    let builder = EventBuilder::new(kind, content)
        .tags(tags.clone())
        .custom_created_at(next_ts);
    let event = publish_queue::signing::sign_event_builder_for_session(
        builder,
        Some(pubkey),
        Some(session_gen),
    )
    .await
    .map_err(|e| {
        if !crate::stores::auth_store::session_current(session_gen) {
            VerifiedPublishError::SessionChanged
        } else {
            VerifiedPublishError::Sign(e)
        }
    })?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err(VerifiedPublishError::SessionChanged);
    }
    if rebased {
        let mut added: Vec<Tag> = mutation.add.clone();
        added.extend(mutation.add_unless.iter().map(|(tag, _)| tag.clone()));
        record_rebase_with_options(
            &key,
            &added,
            &mutation.remove,
            &options.extra_filter_tags,
            &options.extra_probe_relays,
        );
    }
    remember_published(&key, &event);
    crate::stores::list_backup_guard::observe_outbound_event(&event, None);
    let mut metadata = HashMap::new();
    if options.allow_write_fallback {
        metadata.insert(
            publish_queue::processor::ALLOW_WRITE_FALLBACK.to_string(),
            "1".to_string(),
        );
    }
    let event_id = publish_queue::enqueue_and_return_id(
        event,
        event_type,
        options.target_relays,
        metadata,
    )
    .await;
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

/// Apply a private-first NIP-51 list mutation to `(public_tags, private_tags)`.
///
/// - Additions (`add` / `add_unless`) are inserted into `private_tags` ONLY when
///   not already present in either `public_tags` or `private_tags`.
/// - Removals (`remove`) strip matching entries from BOTH `public_tags` and
///   `private_tags`, so unmuting/unblocking a legacy public entry or a private
///   entry always succeeds.
/// - Unknown public and private tags are preserved verbatim.
pub(crate) fn apply_private_list_mutation(
    original_public: &[Tag],
    original_private: &[Tag],
    mutation: &ListMutation,
    d_tag: Option<&str>,
    has_base: bool,
) -> (Vec<Tag>, Vec<Tag>, bool) {
    let mut public_tags: Vec<Tag> = original_public
        .iter()
        .filter(|tag| !mutation.remove.iter().any(|predicate| predicate(tag)))
        .cloned()
        .collect();
    let mut private_tags: Vec<Tag> = original_private
        .iter()
        .filter(|tag| !mutation.remove.iter().any(|predicate| predicate(tag)))
        .cloned()
        .collect();
    for tag in &mutation.add {
        if !public_tags.contains(tag) && !private_tags.contains(tag) {
            private_tags.push(tag.clone());
        }
    }
    for (tag, unless) in &mutation.add_unless {
        let already = public_tags.iter().any(unless)
            || private_tags.iter().any(unless)
            || public_tags.contains(tag)
            || private_tags.contains(tag);
        if !already {
            private_tags.push(tag.clone());
        }
    }
    if !has_base
        && let Some(d) = d_tag {
            public_tags.insert(0, Tag::identifier(d));
        }
    let changed = public_tags != original_public || private_tags != original_private;
    (public_tags, private_tags, changed)
}

/// Publish a private-by-default mutation to a NIP-51 replaceable list (e.g.
/// kind 10000 mute list), with the same verified-base guarantees as
/// [`publish_verified_replaceable`].
///
/// Additions are NIP-44 encrypted in `content`; removals clear matching tags
/// from BOTH public `tags` and private encrypted `content`. If the existing
/// list has non-empty `content` that cannot be decrypted, this aborts with an
/// error rather than overwriting private entries.
pub async fn publish_verified_private_list_mutation(
    kind: Kind,
    d_tag: Option<String>,
    mutation: ListMutation,
    event_type: QueueEventType,
) -> Result<Published, VerifiedPublishError> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err(VerifiedPublishError::NotSignedIn);
    }
    let session_gen = crate::stores::auth_store::session_generation();
    let client = nostr_client::get_client().ok_or(VerifiedPublishError::NotSignedIn)?;
    let pubkey_hex = crate::stores::auth_store::get_pubkey()
        .and_then(|pubkey| crate::utils::nips::nip19::normalize_pubkey(&pubkey).ok())
        .ok_or(VerifiedPublishError::NotSignedIn)?;
    let pubkey = PublicKey::parse(&pubkey_hex).map_err(|_| VerifiedPublishError::NotSignedIn)?;

    let key = event_key(&pubkey, kind, d_tag.as_deref());
    let serialization_lock = lock_for(&key);
    let _serialization = serialization_lock.lock().await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err(VerifiedPublishError::SessionChanged);
    }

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
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err(VerifiedPublishError::SessionChanged);
    }
    if let Some(published) = last_published(&key)
        && database.as_ref().map(|db| published.created_at > db.created_at).unwrap_or(true) {
            database = Some(published);
        }
    let pending_in_queue = database.as_ref().is_some_and(|db| {
        still_queued(
            &publish_queue::PUBLISH_QUEUE.resolve().events().read(),
            &db.id.to_hex(),
        )
    });
    let connected_read_relays = connected_read_relays(&client).await;
    let relay = if connected_read_relays == 0 {
        Err("No relay connected to verify the current list".to_string())
    } else {
        match nostr_client::fetch_newest_with_quorum(&client, filter, Duration::from_secs(5)).await
        {
            Ok(Some(event)) => Ok(Some(event)),
            Ok(None) if pending_in_queue => {
                Err("Previous update still pending delivery in publish queue".to_string())
            }
            Ok(None) => Ok(None),
            Err(e) => Err(e),
        }
    };
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err(VerifiedPublishError::SessionChanged);
    }
    let base = decide_base(relay, database)?;
    let rebased = matches!(base, Base::Unverified(_));
    let base_event: Option<Event> = match &base {
        Base::Verified(event) | Base::Unverified(event) => Some((**event).clone()),
        Base::VerifiedEmpty => None,
    };

    let original_public: Vec<Tag> = base_event
        .as_ref()
        .map(|event| event.tags.clone().to_vec())
        .unwrap_or_default();
    let original_private: Vec<Tag> = match &base_event {
        Some(event) if !event.content.trim().is_empty() => {
            let decrypted = crate::utils::list_encryption::decrypt_private_tags(event)
                .await
                .map_err(|e| {
                    if !crate::stores::auth_store::session_current(session_gen) {
                        VerifiedPublishError::SessionChanged
                    } else {
                        VerifiedPublishError::InvalidBase(format!(
                            "Cannot modify list: failed to decrypt existing private entries ({e})"
                        ))
                    }
                })?;
            if !crate::stores::auth_store::session_current(session_gen) {
                return Err(VerifiedPublishError::SessionChanged);
            }
            decrypted
        }
        _ => Vec::new(),
    };
    if let Some(ref base_ev) = base_event {
        crate::stores::list_backup_guard::observe_inbound_event(
            base_ev,
            Some(original_private.len()),
        );
    }

    let (public_tags, private_tags, changed) = apply_private_list_mutation(
        &original_public,
        &original_private,
        &mutation,
        d_tag.as_deref(),
        base_event.is_some(),
    );
    if !changed
        && let Some(event) = &base_event {
            log::info!(
                "Private replaceable event {} already in the requested state",
                event.id
            );
            return Ok(Published {
                event_id: event.id,
                changed: false,
                rebased,
                tags: public_tags,
            });
        }

    let encrypted_content =
        crate::utils::list_encryption::encrypt_private_tags_for_pubkey(&private_tags, pubkey)
            .await
            .map_err(|e| {
                if !crate::stores::auth_store::session_current(session_gen) {
                    VerifiedPublishError::SessionChanged
                } else {
                    VerifiedPublishError::Sign(e)
                }
            })?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err(VerifiedPublishError::SessionChanged);
    }
    let now_ts = Timestamp::from(crate::platform::timestamp::now_secs());
    let next_ts = base_event
        .as_ref()
        .map(|b| now_ts.max(b.created_at + 1))
        .unwrap_or(now_ts);
    let builder = EventBuilder::new(kind, encrypted_content)
        .tags(public_tags.clone())
        .custom_created_at(next_ts);
    let event = publish_queue::signing::sign_event_builder_for_session(
        builder,
        Some(pubkey),
        Some(session_gen),
    )
    .await
    .map_err(|e| {
        if !crate::stores::auth_store::session_current(session_gen) {
            VerifiedPublishError::SessionChanged
        } else {
            VerifiedPublishError::Sign(e)
        }
    })?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err(VerifiedPublishError::SessionChanged);
    }
    if rebased {
        let mut added: Vec<Tag> = mutation.add.clone();
        added.extend(mutation.add_unless.iter().map(|(tag, _)| tag.clone()));
        record_rebase(&key, &added, &mutation.remove);
    }
    remember_published(&key, &event);
    crate::stores::list_backup_guard::observe_outbound_event(&event, Some(private_tags.len()));
    if rebased {
        let removed_keys: std::collections::HashSet<String> = original_public
            .iter()
            .filter(|t| !public_tags.contains(t))
            .chain(
                original_private
                    .iter()
                    .filter(|t| !private_tags.contains(t)),
            )
            .map(tag_key)
            .collect();
        let remove_preds: Vec<TagPredicate> = if removed_keys.is_empty() {
            Vec::new()
        } else {
            vec![Box::new(move |t: &Tag| removed_keys.contains(&tag_key(t)))]
        };
        let added_tags: Vec<Tag> = public_tags
            .iter()
            .filter(|t| !original_public.contains(t))
            .chain(
                private_tags
                    .iter()
                    .filter(|t| !original_private.contains(t)),
            )
            .cloned()
            .collect();
        if !added_tags.is_empty() || !remove_preds.is_empty() {
            record_rebase(&key, &added_tags, &remove_preds);
        }
    }
    let event_id = publish_queue::enqueue_and_return_id(event, event_type, None, HashMap::new()).await;
    log::info!(
        "Published private list {} {} (rebased: {rebased})",
        kind.as_u16(),
        event_id
    );
    Ok(Published {
        event_id,
        changed: true,
        rebased,
        tags: public_tags,
    })
}

/// Move a matching entry atomically between `public_tags` and `private_tags`,
/// preserving the original tag's extra fields (such as relay hints) verbatim.
///
/// If the entry is not currently present in either bucket, `fallback_tag` is
/// added to the destination bucket. All other tags remain untouched.
pub(crate) fn apply_move_list_entry(
    original_public: &[Tag],
    original_private: &[Tag],
    matches_entry: impl Fn(&Tag) -> bool,
    fallback_tag: &Tag,
    to_private: bool,
    d_tag: Option<&str>,
    has_base: bool,
) -> (Vec<Tag>, Vec<Tag>, bool) {
    let existing = original_public
        .iter()
        .chain(original_private.iter())
        .find(|tag| matches_entry(tag))
        .cloned()
        .unwrap_or_else(|| fallback_tag.clone());
    let mut public_tags: Vec<Tag> = original_public
        .iter()
        .filter(|tag| !matches_entry(tag))
        .cloned()
        .collect();
    let mut private_tags: Vec<Tag> = original_private
        .iter()
        .filter(|tag| !matches_entry(tag))
        .cloned()
        .collect();
    if to_private {
        private_tags.push(existing);
    } else {
        public_tags.push(existing);
    }
    if !has_base
        && let Some(d) = d_tag
    {
        public_tags.insert(0, Tag::identifier(d));
    }
    let changed = public_tags != original_public || private_tags != original_private;
    (public_tags, private_tags, changed)
}

/// Apply separate mutations to public tags and private encrypted tags in one
/// atomic verified NIP-51 publish.
pub(crate) fn apply_dual_list_mutation(
    original_public: &[Tag],
    original_private: &[Tag],
    public_mutation: &ListMutation,
    private_mutation: &ListMutation,
    d_tag: Option<&str>,
    has_base: bool,
) -> (Vec<Tag>, Vec<Tag>, bool) {
    let mut public_tags: Vec<Tag> = original_public
        .iter()
        .filter(|tag| !public_mutation.remove.iter().any(|p| p(tag)))
        .cloned()
        .collect();
    for tag in &public_mutation.add {
        if !public_tags.contains(tag) {
            public_tags.push(tag.clone());
        }
    }
    for (tag, unless) in &public_mutation.add_unless {
        if !public_tags.iter().any(unless) && !public_tags.contains(tag) {
            public_tags.push(tag.clone());
        }
    }

    let mut private_tags: Vec<Tag> = original_private
        .iter()
        .filter(|tag| !private_mutation.remove.iter().any(|p| p(tag)))
        .cloned()
        .collect();
    for tag in &private_mutation.add {
        if !private_tags.contains(tag) {
            private_tags.push(tag.clone());
        }
    }
    for (tag, unless) in &private_mutation.add_unless {
        if !private_tags.iter().any(unless) && !private_tags.contains(tag) {
            private_tags.push(tag.clone());
        }
    }

    if !has_base
        && let Some(d) = d_tag
        && !public_tags.iter().any(|t| t.kind() == "d")
    {
        public_tags.insert(0, Tag::identifier(d));
    }
    let changed = public_tags != original_public || private_tags != original_private;
    (public_tags, private_tags, changed)
}

/// Atomically move a list entry between public cleartext tags and NIP-44
/// encrypted private tags in a single verified replaceable publish.
pub async fn publish_verified_move_list_entry(
    kind: Kind,
    d_tag: Option<String>,
    matches_entry: impl Fn(&Tag) -> bool + Send + Sync + 'static,
    fallback_tag: Tag,
    to_private: bool,
    event_type: QueueEventType,
) -> Result<Published, VerifiedPublishError> {
    publish_verified_transform_buckets(
        kind,
        d_tag,
        event_type,
        move |original_public, original_private, d, has_base| {
            apply_move_list_entry(
                original_public,
                original_private,
                &matches_entry,
                &fallback_tag,
                to_private,
                d,
                has_base,
            )
        },
    )
    .await
}

/// Publish separate mutations to public tags and private encrypted tags in one
/// atomic verified NIP-51 replaceable publish.
pub async fn publish_verified_dual_list_mutation(
    kind: Kind,
    d_tag: Option<String>,
    public_mutation: ListMutation,
    private_mutation: ListMutation,
    event_type: QueueEventType,
) -> Result<Published, VerifiedPublishError> {
    publish_verified_transform_buckets(
        kind,
        d_tag,
        event_type,
        move |original_public, original_private, d, has_base| {
            apply_dual_list_mutation(
                original_public,
                original_private,
                &public_mutation,
                &private_mutation,
                d,
                has_base,
            )
        },
    )
    .await
}

async fn publish_verified_transform_buckets<F>(
    kind: Kind,
    d_tag: Option<String>,
    event_type: QueueEventType,
    transform: F,
) -> Result<Published, VerifiedPublishError>
where
    F: FnOnce(&[Tag], &[Tag], Option<&str>, bool) -> (Vec<Tag>, Vec<Tag>, bool),
{
    if !*nostr_client::HAS_SIGNER.read() {
        return Err(VerifiedPublishError::NotSignedIn);
    }
    let session_gen = crate::stores::auth_store::session_generation();
    let client = nostr_client::get_client().ok_or(VerifiedPublishError::NotSignedIn)?;
    let pubkey_hex = crate::stores::auth_store::get_pubkey()
        .and_then(|pubkey| crate::utils::nips::nip19::normalize_pubkey(&pubkey).ok())
        .ok_or(VerifiedPublishError::NotSignedIn)?;
    let pubkey = PublicKey::parse(&pubkey_hex).map_err(|_| VerifiedPublishError::NotSignedIn)?;

    let key = event_key(&pubkey, kind, d_tag.as_deref());
    let serialization_lock = lock_for(&key);
    let _serialization = serialization_lock.lock().await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err(VerifiedPublishError::SessionChanged);
    }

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
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err(VerifiedPublishError::SessionChanged);
    }
    if let Some(published) = last_published(&key)
        && database
            .as_ref()
            .map(|db| published.created_at > db.created_at)
            .unwrap_or(true)
    {
        database = Some(published);
    }
    let pending_in_queue = database.as_ref().is_some_and(|db| {
        still_queued(
            &publish_queue::PUBLISH_QUEUE.resolve().events().read(),
            &db.id.to_hex(),
        )
    });
    let connected_read_relays = connected_read_relays(&client).await;
    let relay = if connected_read_relays == 0 {
        Err("No relay connected to verify the current list".to_string())
    } else {
        match nostr_client::fetch_newest_with_quorum(&client, filter, Duration::from_secs(5)).await
        {
            Ok(Some(event)) => Ok(Some(event)),
            Ok(None) if pending_in_queue => {
                Err("Previous update still pending delivery in publish queue".to_string())
            }
            Ok(None) => Ok(None),
            Err(e) => Err(e),
        }
    };
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err(VerifiedPublishError::SessionChanged);
    }
    let base = decide_base(relay, database)?;
    let rebased = matches!(base, Base::Unverified(_));
    let base_event: Option<Event> = match &base {
        Base::Verified(event) | Base::Unverified(event) => Some((**event).clone()),
        Base::VerifiedEmpty => None,
    };

    let original_public: Vec<Tag> = base_event
        .as_ref()
        .map(|event| event.tags.clone().to_vec())
        .unwrap_or_default();
    let original_private: Vec<Tag> = match &base_event {
        Some(event) if !event.content.trim().is_empty() => {
            let decrypted = crate::utils::list_encryption::decrypt_private_tags(event)
                .await
                .map_err(|e| {
                    if !crate::stores::auth_store::session_current(session_gen) {
                        VerifiedPublishError::SessionChanged
                    } else {
                        VerifiedPublishError::InvalidBase(format!(
                            "Cannot modify list: failed to decrypt existing private entries ({e})"
                        ))
                    }
                })?;
            if !crate::stores::auth_store::session_current(session_gen) {
                return Err(VerifiedPublishError::SessionChanged);
            }
            decrypted
        }
        _ => Vec::new(),
    };
    if let Some(ref base_ev) = base_event {
        crate::stores::list_backup_guard::observe_inbound_event(
            base_ev,
            Some(original_private.len()),
        );
    }

    let (public_tags, private_tags, changed) = transform(
        &original_public,
        &original_private,
        d_tag.as_deref(),
        base_event.is_some(),
    );
    if !changed
        && let Some(event) = &base_event
    {
        return Ok(Published {
            event_id: event.id,
            changed: false,
            rebased,
            tags: public_tags,
        });
    }

    let encrypted_content =
        crate::utils::list_encryption::encrypt_private_tags_for_pubkey(&private_tags, pubkey)
            .await
            .map_err(|e| {
                if !crate::stores::auth_store::session_current(session_gen) {
                    VerifiedPublishError::SessionChanged
                } else {
                    VerifiedPublishError::Sign(e)
                }
            })?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err(VerifiedPublishError::SessionChanged);
    }
    let now_ts = Timestamp::from(crate::platform::timestamp::now_secs());
    let next_ts = base_event
        .as_ref()
        .map(|b| now_ts.max(b.created_at + 1))
        .unwrap_or(now_ts);
    let builder = EventBuilder::new(kind, encrypted_content)
        .tags(public_tags.clone())
        .custom_created_at(next_ts);
    let event = publish_queue::signing::sign_event_builder_for_session(
        builder,
        Some(pubkey),
        Some(session_gen),
    )
    .await
    .map_err(|e| {
        if !crate::stores::auth_store::session_current(session_gen) {
            VerifiedPublishError::SessionChanged
        } else {
            VerifiedPublishError::Sign(e)
        }
    })?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err(VerifiedPublishError::SessionChanged);
    }
    remember_published(&key, &event);
    crate::stores::list_backup_guard::observe_outbound_event(&event, Some(private_tags.len()));
    if rebased {
        let removed_keys: std::collections::HashSet<String> = original_public
            .iter()
            .filter(|t| !public_tags.contains(t))
            .chain(
                original_private
                    .iter()
                    .filter(|t| !private_tags.contains(t)),
            )
            .map(tag_key)
            .collect();
        let remove_preds: Vec<TagPredicate> = if removed_keys.is_empty() {
            Vec::new()
        } else {
            vec![Box::new(move |t: &Tag| removed_keys.contains(&tag_key(t)))]
        };
        let added_tags: Vec<Tag> = public_tags
            .iter()
            .filter(|t| !original_public.contains(t))
            .chain(
                private_tags
                    .iter()
                    .filter(|t| !original_private.contains(t)),
            )
            .cloned()
            .collect();
        if !added_tags.is_empty() || !remove_preds.is_empty() {
            record_rebase(&key, &added_tags, &remove_preds);
        }
    }
    let event_id = publish_queue::enqueue_and_return_id(event, event_type, None, HashMap::new()).await;
    Ok(Published {
        event_id,
        changed: true,
        rebased,
        tags: public_tags,
    })
}

// ─── Optimistic lists ───────────────────────────────────────────────────
//
// Some of the account's lists are kept in a signal and mirrored to one
// replaceable event. A change to any of them follows the same steps: move
// the signal first, publish the change as a delta on the event's newest
// verified version, wait for the queue to deliver it (the next change
// resolves its base against it), and undo the signal move exactly if the
// publish failed. The steps are here, once; what differs between the lists
// is [`OptimisticList`].

/// One change to an optimistic list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListChange<E> {
    /// Put `entry` on the list. An entry already there is left as it is.
    Add(E),
    /// Take `entry` off the list.
    Remove(E),
}

/// What a [`ListChange::apply`] did to a list — what its undo has to take
/// back. An undo is exact only against this: an add of an entry that was
/// already there moved nothing, and undoing it as if it had would take the
/// entry off a list it never got put on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    /// The entry went onto the list.
    Added,
    /// The entry came off the list, where it stood at this position.
    Removed(usize),
    /// The list already matched the change.
    AlreadySo,
}

impl<E: Clone + PartialEq> ListChange<E> {
    /// The entry the change concerns.
    pub fn entry(&self) -> &E {
        match self {
            Self::Add(entry) | Self::Remove(entry) => entry,
        }
    }

    /// Whether the change concerns `entry`.
    pub fn concerns(&self, entry: &E) -> bool {
        self.entry() == entry
    }

    /// Reflect the change in `list`.
    pub fn apply(&self, list: &mut Vec<E>) -> Applied {
        match self {
            Self::Add(entry) => {
                if list.contains(entry) {
                    Applied::AlreadySo
                } else {
                    list.push(entry.clone());
                    Applied::Added
                }
            }
            Self::Remove(entry) => match list.iter().position(|listed| listed == entry) {
                Some(stood_at) => {
                    list.remove(stood_at);
                    Applied::Removed(stood_at)
                }
                None => Applied::AlreadySo,
            },
        }
    }

    /// Take back what [`apply`](Self::apply) did: an added entry comes off,
    /// a removed one goes back where it stood. A change that moved nothing
    /// is not undone.
    pub fn undo(&self, list: &mut Vec<E>, applied: Applied) {
        match (self, applied) {
            (Self::Add(entry), Applied::Added) => {
                if let Some(at) = list.iter().position(|listed| listed == entry) {
                    list.remove(at);
                }
            }
            (Self::Remove(entry), Applied::Removed(stood_at)) if !list.contains(entry) => {
                list.insert(stood_at.min(list.len()), entry.clone());
            }
            _ => {}
        }
    }
}

/// What the shared sync keeps for one list between its changes. One static
/// per list; [`OptimisticList::cell`] hands it out.
pub struct ListSyncCell<E> {
    /// The changes whose publish failed, in order, each with what it did to
    /// the signal before it was undone there.
    failed: std::sync::Mutex<Vec<(ListChange<E>, Applied)>>,
    /// Serializes this list's publishes. The verified-publish helper's own
    /// lock covers signing and enqueueing only; delivery is asynchronous,
    /// and the publish queue keeps only the newest queued version of a
    /// replaceable event — two changes in flight at once would drop the
    /// first.
    serialized: tokio::sync::Mutex<()>,
}

impl<E> Default for ListSyncCell<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E> ListSyncCell<E> {
    pub const fn new() -> Self {
        Self {
            failed: std::sync::Mutex::new(Vec::new()),
            serialized: tokio::sync::Mutex::const_new(()),
        }
    }

    fn failed(&self) -> std::sync::MutexGuard<'_, Vec<(ListChange<E>, Applied)>> {
        self.failed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Keep `change`, and what it did to the signal, for a retry.
    pub fn record(&self, change: ListChange<E>, applied: Applied) {
        self.failed().push((change, applied));
    }

    /// Forget every failed change concerning `entry`: a later change to it
    /// succeeded, or superseded them.
    pub fn forget(&self, entry: &E)
    where
        E: Clone + PartialEq,
    {
        self.failed().retain(|(failed, _)| !failed.concerns(entry));
    }

    /// Take every failed change back, for a retry.
    #[cfg(test)]
    pub fn take_failed(&self) -> Vec<(ListChange<E>, Applied)> {
        std::mem::take(&mut *self.failed())
    }

    /// Forget the failed changes without retrying them.
    pub fn clear_failed(&self) {
        self.failed().clear();
    }

    async fn serialized(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.serialized.lock().await
    }
}

/// An account list kept in a signal and mirrored to one replaceable event,
/// changed through [`OptimisticListSync`].
pub trait OptimisticList: 'static {
    /// One entry of the list, as kept in the signal. Two entries are the
    /// same entry when they compare equal.
    type Entry: Clone + PartialEq + Eq + Send + Sync + 'static;
    /// The replaceable event that holds the list.
    const KIND: Kind;
    /// How the publish queue labels a new version of the event.
    const EVENT_TYPE: QueueEventType;
    /// The list's name for logs ("bookmark list").
    const NAME: &'static str;
    /// The list as currently shown.
    fn read() -> Vec<Self::Entry>;
    /// Replace the list as currently shown.
    fn write(list: Vec<Self::Entry>);
    /// Read the list back from the relays. Called when a publish changed
    /// nothing because the verified list already matched the request and
    /// the signal did not.
    fn reload() -> impl Future<Output = Result<(), String>>;
    /// The change as the verified-publish helper applies it to the event:
    /// what it adds, and which tags it takes to name the entry it removes.
    fn mutation(change: &ListChange<Self::Entry>) -> ListMutation;
    /// The list's bookkeeping.
    fn cell() -> &'static ListSyncCell<Self::Entry>;
}

/// Whether a failed publish is worth retrying right away: the relays could
/// not be asked, or no longer serve a list the device still holds. A
/// missing signer, a dismissed signature or an unverifiable base is for the
/// user to resolve.
fn is_transient(error: &VerifiedPublishError) -> bool {
    matches!(
        error,
        VerifiedPublishError::FetchFailed(_) | VerifiedPublishError::EmptyBaseWhileLocalDataExists
    )
}

/// Retries for a publish that failed for a reason that can clear on its own.
const MAX_RETRIES: u32 = 3;
/// How long to wait for the publish queue to deliver an event before the
/// next change is published anyway.
const DELIVERY_WAIT: Duration = Duration::from_secs(10);
const DELIVERY_POLL: Duration = Duration::from_millis(100);

/// Whether `event_id` is still waiting in the queue to be delivered (or
/// given up on).
fn still_queued(queued: &[QueuedEvent], event_id: &str) -> bool {
    queued.iter().any(|event| {
        event.event_id == event_id
            && matches!(
                event.status,
                QueueEventStatus::Pending | QueueEventStatus::Publishing
            )
    })
}

/// Wait, bounded, for the publish queue to deliver (or fail on) the
/// event a verified publish returned, so the next change resolves its base
/// with this one already in the database and callers can roll back on terminal
/// delivery failures.
pub async fn wait_for_delivery(event_id: EventId, list: &str) -> Result<(), String> {
    let event_id = event_id.to_hex();
    let mut waited = Duration::ZERO;
    loop {
        let terminal_outcome: Option<Result<(), String>> = {
            let queue = publish_queue::PUBLISH_QUEUE.resolve();
            let events_sig = queue.events();
            let events = events_sig.read();
            match events.iter().find(|e| e.event_id == event_id) {
                None => Some(Ok(())),
                Some(e) => match &e.status {
                    QueueEventStatus::Pending | QueueEventStatus::Publishing => None,
                    QueueEventStatus::Success | QueueEventStatus::PartialFailure => Some(Ok(())),
                    QueueEventStatus::Failed { error }
                    | QueueEventStatus::MaxRetriesExceeded { error } => Some(Err(error.clone())),
                    QueueEventStatus::Aborted => Some(Err("Publish was aborted".to_string())),
                },
            }
        };
        if let Some(outcome) = terminal_outcome {
            return outcome;
        }
        if waited >= DELIVERY_WAIT {
            log::warn!("{list} event {event_id} is still queued after {waited:?}; continuing");
            return Ok(());
        }
        crate::platform::timer::sleep(DELIVERY_POLL).await;
        waited += DELIVERY_POLL;
    }
}

/// The shared change flow of an [`OptimisticList`]: `L` says which list.
pub struct OptimisticListSync<L: OptimisticList>(PhantomData<L>);

impl<L: OptimisticList> OptimisticListSync<L> {
    /// Reflect `change` in the signal, publish it, and undo it locally if
    /// the publish failed — so the UI never shows an entry that is not on
    /// the user's relays. A publish that changed nothing means the verified
    /// list already matched the request and the signal did not: reload it.
    pub async fn apply(change: ListChange<L::Entry>) -> Result<(), String> {
        let session_gen = crate::stores::auth_store::session_generation();
        let mut list = L::read();
        let applied = change.apply(&mut list);
        L::write(list);
        match Self::publish(&change, session_gen).await {
            Ok(published) if published.changed => {
                if !crate::stores::auth_store::session_current(session_gen) {
                    return Err(VerifiedPublishError::SessionChanged.to_string());
                }
                L::cell().forget(change.entry());
                Ok(())
            }
            Ok(_) => {
                if !crate::stores::auth_store::session_current(session_gen) {
                    return Err(VerifiedPublishError::SessionChanged.to_string());
                }
                L::cell().forget(change.entry());
                if let Err(e) = L::reload().await {
                    log::warn!("Could not reload the {} after an unchanged publish: {e}", L::NAME);
                }
                Ok(())
            }
            Err(VerifiedPublishError::SessionChanged) => {
                Err(VerifiedPublishError::SessionChanged.to_string())
            }
            Err(error) => {
                if !crate::stores::auth_store::session_current(session_gen) {
                    return Err(VerifiedPublishError::SessionChanged.to_string());
                }
                let mut list = L::read();
                change.undo(&mut list, applied);
                L::write(list);
                L::cell().record(change, applied);
                Err(error.to_string())
            }
        }
    }

    /// Publish one change on the newest version of the list, retrying
    /// transient failures with backoff and waiting for delivery.
    async fn publish(
        change: &ListChange<L::Entry>,
        session_gen: u64,
    ) -> Result<Published, VerifiedPublishError> {
        let _serialized = L::cell().serialized().await;
        if !crate::stores::auth_store::session_current(session_gen) {
            return Err(VerifiedPublishError::SessionChanged);
        }
        let mut retry_count = 0u32;
        let result = loop {
            if !crate::stores::auth_store::session_current(session_gen) {
                return Err(VerifiedPublishError::SessionChanged);
            }
            match publish_verified_replaceable(
                L::KIND,
                None,
                L::mutation(change),
                L::EVENT_TYPE,
            )
            .await
            {
                Err(error) if is_transient(&error) && retry_count < MAX_RETRIES => {
                    let delay = Duration::from_millis(1000 << retry_count);
                    log::warn!("{} publish failed ({error}); retrying in {delay:?}", L::NAME);
                    crate::platform::timer::sleep(delay).await;
                    if !crate::stores::auth_store::session_current(session_gen) {
                        return Err(VerifiedPublishError::SessionChanged);
                    }
                    retry_count += 1;
                }
                result => break result,
            }
        };
        if !crate::stores::auth_store::session_current(session_gen) {
            return Err(VerifiedPublishError::SessionChanged);
        }
        match result {
            Ok(published) => {
                if let Err(err) = wait_for_delivery(published.event_id, L::NAME).await {
                    forget_failed_publish(&published.event_id.to_hex());
                    if !crate::stores::auth_store::session_current(session_gen) {
                        return Err(VerifiedPublishError::SessionChanged);
                    }
                    return Err(VerifiedPublishError::DeliveryFailed(err));
                }
                if !crate::stores::auth_store::session_current(session_gen) {
                    return Err(VerifiedPublishError::SessionChanged);
                }
                Ok(published)
            }
            Err(VerifiedPublishError::SessionChanged) => Err(VerifiedPublishError::SessionChanged),
            Err(error) => {
                if !crate::stores::auth_store::session_current(session_gen) {
                    return Err(VerifiedPublishError::SessionChanged);
                }
                Err(error)
            }
        }
    }

    /// Dismiss the failure: the failed changes stay undone and are
    /// forgotten.
    pub fn dismiss() {
        L::cell().clear_failed();
    }
}

/// Test-only: the tags a publish of `mutation` on `base` would produce, for
/// a store's own tests to pin what its deltas do to its list.
#[cfg(any(test, feature = "test-support"))]
pub fn preview_mutation(
    base: Option<&Event>,
    mutation: &ListMutation,
    d_tag: Option<&str>,
) -> Vec<Tag> {
    apply_mutation(base, mutation, d_tag).0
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

    fn queued(event_id: &str, status: QueueEventStatus) -> QueuedEvent {
        QueuedEvent {
            id: format!("queue-{event_id}"),
            event_json: "{}".to_string(),
            event_type: QueueEventType::Other("seed".to_string()),
            event_id: event_id.to_string(),
            pubkey: "pubkey".to_string(),
            owner_pubkey: None,
            status,
            target_relays: None,
            created_at: 1,
            retry_count: 0,
            max_retries: 5,
            last_retry_at: None,
            metadata: HashMap::new(),
            kind: None,
            d_tag: None,
            relay_outcomes: HashMap::new(),
        }
    }

    /// The signal move and its undo are exact inverses — a removed entry
    /// goes back where it stood, not at the end; an add of an entry already
    /// there moves nothing, and its undo takes nothing off.
    #[test]
    fn a_change_and_its_undo_leave_the_list_as_it_was() {
        let before = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        for entry in ["a", "b", "c"] {
            let mut list = before.clone();
            let applied = ListChange::Remove(entry.to_string()).apply(&mut list);
            assert_eq!(applied, Applied::Removed(before.iter().position(|e| e == entry).unwrap()));
            ListChange::Remove(entry.to_string()).undo(&mut list, applied);
            assert_eq!(list, before, "remove {entry}");
        }
        for (entry, applied) in [("d", Applied::Added), ("a", Applied::AlreadySo)] {
            let mut list = before.clone();
            assert_eq!(ListChange::Add(entry.to_string()).apply(&mut list), applied);
            ListChange::Add(entry.to_string()).undo(&mut list, applied);
            assert_eq!(list, before, "add {entry}");
        }
        // The removal of an entry that is not there moved nothing.
        let mut list = before.clone();
        assert_eq!(
            ListChange::Remove("d".to_string()).apply(&mut list),
            Applied::AlreadySo
        );
        // An undo is not made twice, and a position past the end lands at it.
        let mut list = before.clone();
        ListChange::Remove("a".to_string()).undo(&mut list, Applied::Removed(9));
        assert_eq!(list[0], "a".to_string());
        ListChange::Add("d".to_string()).undo(&mut list, Applied::Added);
        assert_eq!(list, before);
    }

    #[test]
    fn a_cell_keeps_the_failed_changes_in_order_until_they_are_retried_or_forgotten() {
        let cell = ListSyncCell::<String>::new();
        cell.record(ListChange::Add("a".to_string()), Applied::Added);
        cell.record(ListChange::Add("b".to_string()), Applied::Added);
        cell.record(ListChange::Remove("a".to_string()), Applied::Removed(0));
        // A later change to "a" supersedes both of its failed changes.
        cell.forget(&"a".to_string());
        assert_eq!(
            cell.take_failed(),
            vec![(ListChange::Add("b".to_string()), Applied::Added)]
        );
        assert!(cell.take_failed().is_empty(), "taken is taken");
        cell.record(ListChange::Add("c".to_string()), Applied::Added);
        cell.clear_failed();
        assert!(cell.take_failed().is_empty(), "cleared is cleared");
    }

    #[test]
    fn delivery_is_waited_for_only_while_the_event_is_still_on_its_way() {
        let id = "aa".repeat(32);
        assert!(still_queued(&[queued(&id, QueueEventStatus::Pending)], &id));
        assert!(still_queued(&[queued(&id, QueueEventStatus::Publishing)], &id));
        // Delivered, failed or given up on: nothing left to wait for.
        for done in [
            QueueEventStatus::Success,
            QueueEventStatus::Failed { error: "relay".to_string() },
            QueueEventStatus::Aborted,
        ] {
            assert!(!still_queued(&[queued(&id, done)], &id));
        }
        // Another event's delivery says nothing about this one.
        assert!(!still_queued(&[queued(&"bb".repeat(32), QueueEventStatus::Pending)], &id));
        assert!(!still_queued(&[], &id));
    }

    #[test]
    fn record_rebase_merges_additions_and_prunes_removed_tags() {
        let keys = Keys::generate();
        let key = event_key(&keys.public_key(), Kind::MuteList, None);
        let tag_a = e_tag(1);
        let tag_b = e_tag(2);
        let tag_a_hex = tag_a.content().unwrap().to_string();

        REBASED_MUTATIONS.lock().unwrap().remove(&key);
        record_rebase(&key, std::slice::from_ref(&tag_a), &[]);
        record_rebase(&key, &[tag_a.clone(), tag_b.clone()], &[]);
        {
            let map = REBASED_MUTATIONS.lock().unwrap();
            let recorded = map.get(&key).expect("entry recorded");
            assert_eq!(recorded.added.len(), 2, "duplicate tag_a must not be added twice");
            assert!(recorded.added.contains(&tag_key(&tag_a)));
            assert!(recorded.added.contains(&tag_key(&tag_b)));
        }

        // Offline remove of tag_a prunes it from pending rebase entries.
        let remove_pred: TagPredicate = Box::new(move |t: &Tag| {
            t.kind() == "e" && t.content() == Some(tag_a_hex.as_str())
        });
        record_rebase(&key, &[], &[remove_pred]);
        {
            let map = REBASED_MUTATIONS.lock().unwrap();
            let recorded = map.get(&key).expect("tag_b remains");
            assert_eq!(recorded.added, vec![tag_key(&tag_b)]);
        }

        // Private tag present in decrypted remote set reconciles with zero conflicts.
        let missing = find_missing_rebased_tags(&[tag_key(&tag_b)], &[tag_key(&tag_b)]);
        assert!(missing.is_empty());

        REBASED_MUTATIONS.lock().unwrap().remove(&key);
    }

    #[test]
    fn record_rebase_with_options_retains_extra_tags_and_relays() {
        let keys = Keys::generate();
        let key = event_key(&keys.public_key(), Kind::from(30078), Some("fav-list"));
        let tag_a = Tag::custom("a", vec!["31237:aa:st-1"]);
        let l_tag = (
            SingleLetterTag::from_char('l').unwrap(),
            "wavefunc_user_favourite_list".to_string(),
        );
        let relays = vec!["wss://relay.wavefunc.live".to_string()];

        REBASED_MUTATIONS.lock().unwrap().remove(&key);
        record_rebase_with_options(
            &key,
            std::slice::from_ref(&tag_a),
            &[],
            std::slice::from_ref(&l_tag),
            &relays,
        );
        {
            let map = REBASED_MUTATIONS.lock().unwrap();
            let rec = map.get(&key).expect("record exists");
            assert_eq!(rec.extra_filter_tags, vec![l_tag.clone()]);
            assert_eq!(rec.extra_probe_relays, relays);
        }
        let filtered = apply_extra_filter_tags(
            Filter::new().kind(Kind::from(30078)),
            std::slice::from_ref(&l_tag),
        );
        assert!(filtered
            .generic_tags
            .get(&l_tag.0)
            .is_some_and(|vals| vals.contains("wavefunc_user_favourite_list")));
        REBASED_MUTATIONS.lock().unwrap().remove(&key);
    }
}
