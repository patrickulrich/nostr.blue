//! Follow/unfollow (kind 3)
//!
//! Functions for managing contacts list (NIP-02).
use crate::stores::replaceable_publish::{ListMutation, Published, publish_verified_replaceable};
use super::fetching::fetch_events_aggregated;
use super::signals::{
    get_cache_generation, get_contacts_cache, invalidate_contacts_cache, CachedContacts,
};
use dioxus::prelude::ReadableExt;
use nostr_sdk::prelude::*;
use std::sync::LazyLock;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, OnceCell};
/// nostr-sdk pattern: Minimum interval between background refresh spawns (60 seconds)
const BACKGROUND_REFRESH_COOLDOWN_SECS: u64 = 60;
/// Kind 3 (contact list) fetch timeout. Smaller payloads than feed events, fast
/// relays typically respond in <2s, so 5s is plenty.
const CONTACTS_FETCH_TIMEOUT: Duration = Duration::from_secs(5);
/// In-flight dedup: collapses concurrent `fetch_contacts` callers for the
/// same pubkey into a single network round-trip. Cold-start paths in
/// `run_post_login_init`, `load_following_feed_streaming`, and the home route
/// all hit this concurrently without it. Stores the `Result` so all waiters
/// observe the same error/success outcome.
type FetchContactsResult = std::result::Result<Vec<String>, String>;
type InFlightContactsMap =
    Arc<Mutex<HashMap<String, Arc<OnceCell<FetchContactsResult>>>>>;

static IN_FLIGHT_CONTACTS: LazyLock<InFlightContactsMap> =
    LazyLock::new(|| Arc::new(Mutex::new(HashMap::new())));

/// Last follow-set broadcast through `CONTACTS_VERSION`, for change
/// detection (pubkey + followed set). Ordinary refreshes with an unchanged
/// set must NOT bump the version — reactive consumers re-key
/// subscriptions on every bump (plan wave B3).
type BroadcastFollowSet = (String, HashSet<String>);
static LAST_BROADCAST_SET: LazyLock<std::sync::Mutex<Option<BroadcastFollowSet>>> =
    LazyLock::new(|| std::sync::Mutex::new(None));

/// Bump [`CONTACTS_VERSION`](super::signals::CONTACTS_VERSION) if the
/// followed-pubkey set for `pubkey` differs from the last one broadcast
/// (or the account changed). Returns whether a bump happened.
fn maybe_bump_contacts_version(pubkey: &str, contacts: &[EnrichedContact]) -> bool {
    let new_set: HashSet<String> = contacts.iter().map(|c| c.pubkey.clone()).collect();
    let mut last = LAST_BROADCAST_SET
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let changed = match last.as_ref() {
        Some((last_pk, last_set)) => last_pk != pubkey || *last_set != new_set,
        None => true,
    };
    if changed {
        *last = Some((pubkey.to_string(), new_set));
        super::signals::CONTACTS_VERSION.with_mut(|v| *v += 1);
        let bumped = *super::signals::CONTACTS_VERSION.peek();
        log::info!(
            "Follow set changed for {} ({} contacts): CONTACTS_VERSION -> {}",
            pubkey,
            contacts.len(),
            bumped
        );
    }
    changed
}

/// Clear the last-broadcast follow set snapshot (called on logout / invalidation
/// so `is_following_cached` never leaks the outgoing account's follows).
pub(super) fn clear_last_broadcast_set() {
    let mut last = LAST_BROADCAST_SET
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *last = None;
}

/// Synchronous check against the most recently loaded follow set for the
/// current account (zero network, zero async). Used by privacy gates such as
/// `LinkPreviewPolicy::FollowsOnly` and local WoT scoring.
pub fn is_following_cached(pubkey: &str) -> bool {
    let target = nostr::key::PublicKey::parse(pubkey)
        .map(|pk| pk.to_hex())
        .unwrap_or_else(|_| pubkey.to_string());
    let last = LAST_BROADCAST_SET
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    last.as_ref()
        .is_some_and(|(owner, set)| owner == &target || set.contains(&target))
}

/// Snapshot the cached followed pubkeys for the active account without touching
/// the network or holding internal locks across callers.
pub fn get_cached_contact_pubkeys() -> Vec<String> {
    let last = LAST_BROADCAST_SET
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    last.as_ref()
        .map(|(_, set)| set.iter().cloned().collect())
        .unwrap_or_default()
}
/// Enriched contact with optional relay hint and petname (NIP-02)
/// Follows nostr-sdk Contact pattern and CDK derive conventions
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrichedContact {
    pub pubkey: String,
    pub relay_url: Option<String>,
    pub petname: Option<String>,
}
impl EnrichedContact {
    /// Create a new contact with just a pubkey (no relay hint or petname)
    pub fn new(pubkey: String) -> Self {
        Self {
            pubkey,
            relay_url: None,
            petname: None,
        }
    }
}
/// Result of resolving the signed-in user's followed authors (`kind 3` contacts).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FollowedAuthors {
    /// Authenticated user has at least one parseable followed public key.
    Ready(Vec<PublicKey>),
    /// Authenticated user has no parseable followed public keys.
    Empty,
    /// No user is signed in.
    Unauthenticated,
}

/// Resolve the signed-in user's followed public keys in one step.
pub async fn fetch_followed_pubkeys() -> std::result::Result<FollowedAuthors, String> {
    let Some(pubkey_str) = crate::stores::auth_store::get_pubkey() else {
        return Ok(FollowedAuthors::Unauthenticated);
    };
    let contacts = fetch_contacts(pubkey_str).await?;
    let authors: Vec<PublicKey> = contacts
        .iter()
        .filter_map(|c| PublicKey::parse(c).ok())
        .collect();
    if authors.is_empty() {
        Ok(FollowedAuthors::Empty)
    } else {
        Ok(FollowedAuthors::Ready(authors))
    }
}

/// Fetch a user's contact list (kind 3 event)
/// NIP-02: https://github.com/nostr-protocol/nips/blob/master/02.md
/// Uses a 5-minute cache to speed up repeated calls
/// Returns pubkeys only; for relay hints/petnames, see internal enriched functions
///
/// In-flight dedup: concurrent callers for the same pubkey share a single
/// network round-trip via `tokio::sync::OnceCell`. Cold-start paths in
/// `run_post_login_init` and the home feed loader race this without firing
/// multiple relays.
pub async fn fetch_contacts(pubkey_str: String) -> std::result::Result<Vec<String>, String> {
    let normalized_pubkey = crate::utils::nips::nip19::normalize_pubkey(&pubkey_str)?;
    {
        let mut cache = get_contacts_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(ref mut cached) = *cache
            && cached.pubkey == normalized_pubkey
                && cached.cached_at.elapsed() < Duration::from_secs(300)
            {
                log::debug!("Contacts cache hit ({} contacts)", cached.contacts.len());
                let contacts: Vec<String> =
                    cached.contacts.iter().map(|c| c.pubkey.clone()).collect();
                let should_refresh = cached
                    .last_refresh_spawned
                    .map(|t| t.elapsed() >= Duration::from_secs(BACKGROUND_REFRESH_COOLDOWN_SECS))
                    .unwrap_or(true);
                if should_refresh {
                    cached.last_refresh_spawned = Some(universal_time::Instant::now());
                    drop(cache);
                    let start_gen = get_cache_generation();
                    let pk = normalized_pubkey.clone();
                    crate::platform::spawn::spawn_forever_catch_unwind(
                        "contacts_bg_refresh",
                        async move {
                            let _ = fetch_enriched_contacts_from_relay_with_gen(pk, start_gen).await;
                        },
                    );
                } else {
                    log::debug!("Skipping background refresh - cooldown not elapsed");
                }
                return Ok(contacts);
            }
    }

    // In-flight dedup: grab-or-init a OnceCell keyed on the normalized pubkey.
    // The first caller does the network work; concurrent callers await the
    // same future. The cell is removed on completion so a later call can
    // refetch.
    let cell = {
        let mut map = IN_FLIGHT_CONTACTS.lock().await;
        map.entry(normalized_pubkey.clone())
            .or_insert_with(|| Arc::new(OnceCell::new()))
            .clone()
    };

    let start_gen = get_cache_generation();
    let pk_for_init = normalized_pubkey.clone();
    let result = cell
        .get_or_init(|| async move {
            fetch_enriched_contacts_from_relay_with_gen(pk_for_init, start_gen)
                .await
                .map(|enriched| enriched.into_iter().map(|c| c.pubkey).collect())
        })
        .await
        .clone();

    {
        let mut map = IN_FLIGHT_CONTACTS.lock().await;
        if let Some(c) = map.get(&normalized_pubkey)
            && Arc::ptr_eq(c, &cell) {
                map.remove(&normalized_pubkey);
            }
    }

    result
}
/// Internal: Fetch enriched contacts with generation check for background refresh
/// Dioxus pattern: Check generation before write to prevent stale overwrites (memory_cache.rs:45-88)
async fn fetch_enriched_contacts_from_relay_with_gen(
    pubkey_str: String,
    start_gen: u64,
) -> std::result::Result<Vec<EnrichedContact>, String> {
    fetch_enriched_contacts_from_relay_impl(pubkey_str, Some(start_gen)).await
}

/// Internal implementation with optional generation check
async fn fetch_enriched_contacts_from_relay_impl(
    pubkey_str: String,
    start_gen: Option<u64>,
) -> std::result::Result<Vec<EnrichedContact>, String> {
    let normalized_pubkey = crate::utils::nips::nip19::normalize_pubkey(&pubkey_str)?;
    debug_assert!(
        pubkey_str.eq_ignore_ascii_case(&normalized_pubkey) || pubkey_str.starts_with("npub"),
        "Unexpected pubkey format: input '{}' normalized to '{}'",
        pubkey_str,
        normalized_pubkey,
    );
    log::info!(
        "Fetching enriched contacts from relay for: {}",
        normalized_pubkey
    );
    use nostr::event::{Kind};
    use nostr::filter::{Filter};
    use nostr::key::{PublicKey};
    let pubkey =
        PublicKey::from_hex(&normalized_pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::ContactList)
        .limit(1);

    let event: Option<nostr::event::Event> =
        match fetch_events_aggregated(filter, CONTACTS_FETCH_TIMEOUT).await {
            Ok(events) => events.into_iter().max_by_key(|e| e.created_at),
            Err(e) => {
                log::error!("Failed to fetch contacts: {}", e);
                return Err(format!("Failed to fetch contacts: {}", e));
            }
        };

    if let Some(event) = event {
        if let Err(e) = event.verify() {
            log::warn!("Contact list event failed verification: {}", e);
            return Err(format!("Invalid contact list event: {}", e));
        }
        crate::stores::list_backup_guard::observe_inbound_event(&event, None);
        let contacts: Vec<EnrichedContact> = event
            .tags
            .iter()
            .filter_map(|tag| {
                let parts = tag.as_slice();
                if parts.first().map(|s| s.as_str()) != Some("p") || parts.len() < 2 {
                    return None;
                }
                let pubkey_str = parts[1].as_str();
                let normalized_pubkey = match nostr::key::PublicKey::from_hex(pubkey_str)
                    .or_else(|_| nostr::key::PublicKey::parse(pubkey_str))
                {
                    Ok(pk) => pk.to_hex(),
                    Err(_) => {
                        log::debug!(
                            "Skipping invalid pubkey in contact p-tag: {}",
                            pubkey_str
                        );
                        return None;
                    }
                };
                Some(EnrichedContact {
                    pubkey: normalized_pubkey,
                    relay_url: parts
                        .get(2)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string()),
                    petname: parts
                        .get(3)
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string()),
                })
            })
            .collect();
        log::info!("Found {} enriched contacts from relay", contacts.len());
        let current_gen = get_cache_generation();
        if let Some(generation) = start_gen
            && generation != current_gen {
                log::debug!(
                    "Discarding stale background refresh (gen {} vs current {})",
                    generation,
                    current_gen
                );
                return Ok(contacts);
            }
        {
            let mut cache = get_contacts_cache()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let existing_refresh = cache.as_ref().and_then(|c| c.last_refresh_spawned);
            *cache = Some(CachedContacts {
                pubkey: normalized_pubkey.clone(),
                contacts: contacts.clone(),
                cached_at: universal_time::Instant::now(),
                last_refresh_spawned: existing_refresh,
            });
        }
        // Follow-set change detection: bumps CONTACTS_VERSION only when the
        // observed set differs from the last broadcast (multi-client sync,
        // another device's follow, …) so the home realtime subscription
        // re-keys mid-session.
        maybe_bump_contacts_version(&normalized_pubkey, &contacts);
        Ok(contacts)
    } else {
        log::info!("No contact list found for {}", normalized_pubkey);
        let current_gen = get_cache_generation();
        if let Some(generation) = start_gen
            && generation != current_gen {
                log::debug!(
                    "Discarding stale background refresh (gen {} vs current {})",
                    generation,
                    current_gen
                );
                return Ok(Vec::new());
            }
        // Do NOT cache an empty result. Caching empty contacts for 5
        // minutes would poison every subsequent caller — including the
        // home feed, which would fall back to Global instead of showing
        // the user's follows. By returning without caching, the next
        // properly-gated caller can try again immediately.
        let _ = current_gen;
        Ok(Vec::new())
    }
}
/// Whether a contact-list tag names `target`.
fn tag_names_contact(tag: &nostr::event::Tag, target: &nostr::key::PublicKey) -> bool {
    tag.kind() == "p"
        && tag
            .content()
            .and_then(|pk| nostr::key::PublicKey::parse(pk).ok())
            .is_some_and(|pk| pk == *target)
}

/// Apply one change to the user's contact list (kind 3) through the
/// verified-publish helper and refresh the derived caches.
///
/// The change is applied to the newest version of the list; every tag it
/// does not name — relay hints, petnames, anything another client put there
/// — and the `content` are kept verbatim. The old path rebuilt the whole
/// event from a parsed copy, dropping both, and published from whatever the
/// last fetch happened to return.
async fn mutate_contacts(mutation: ListMutation) -> std::result::Result<Published, String> {
    let published = publish_verified_replaceable(
        nostr::event::Kind::ContactList,
        None,
        mutation,
        crate::stores::publish_queue::types::QueueEventType::Contacts,
    )
    .await
    .map_err(|e| e.to_string())?;
    invalidate_contacts_cache();
    if published.changed {
        let current_pubkey = crate::stores::auth_store::get_pubkey().unwrap_or_default();
        // The set changed by our own publish: bump immediately so reactive
        // consumers (home realtime re-keying) don't wait for the next
        // cache-miss network fetch to notice.
        let contacts: Vec<EnrichedContact> = published
            .tags
            .iter()
            .filter(|tag| tag.kind() == "p")
            .filter_map(|tag| tag.content())
            .map(|pk| EnrichedContact::new(pk.to_string()))
            .collect();
        maybe_bump_contacts_version(&current_pubkey, &contacts);
    }
    Ok(published)
}

/// Follow a user (adds to contact list and publishes)
/// Preserves relay hints and petnames of existing contacts
pub async fn follow_user(pubkey_to_follow: String) -> std::result::Result<(), String> {
    let normalized_pubkey = crate::utils::nips::nip19::normalize_pubkey(&pubkey_to_follow)?;
    let target = nostr::key::PublicKey::from_hex(&normalized_pubkey)
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    log::info!("Following user: {}", normalized_pubkey);
    // A bare entry is added only when no entry for this key exists, so an
    // enriched one (relay hint, petname) is never duplicated.
    let published = mutate_contacts(ListMutation::add_tag_unless(
        nostr::event::Tag::public_key(target),
        move |tag| tag_names_contact(tag, &target),
    ))
    .await?;
    if published.changed {
        log::info!("Now following: {}", normalized_pubkey);
    } else {
        log::info!("Already following: {}", normalized_pubkey);
    }
    Ok(())
}

/// Unfollow a user (removes from contact list and publishes)
/// Preserves relay hints and petnames of remaining contacts
pub async fn unfollow_user(pubkey_to_unfollow: String) -> std::result::Result<(), String> {
    let normalized_pubkey = crate::utils::nips::nip19::normalize_pubkey(&pubkey_to_unfollow)?;
    let target = nostr::key::PublicKey::from_hex(&normalized_pubkey)
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    let published = mutate_contacts(ListMutation::remove_where(move |tag| {
        tag_names_contact(tag, &target)
    }))
    .await?;
    if published.changed {
        log::info!("Unfollowed user: {}", normalized_pubkey);
    } else {
        log::info!("Not following: {}", normalized_pubkey);
    }
    Ok(())
}

/// Check if current user is following a specific pubkey
///
/// Uses the cached `fetch_contacts()` function with a 5-minute TTL.
///
/// # Note
/// This may return stale results if contacts changed elsewhere (e.g., from
/// another client). For guaranteed fresh data, call `fetch_contacts_from_relay()`
/// directly to bypass the cache.
///
/// # Return values
/// - `Ok(true)` if the user is following the pubkey
/// - `Ok(false)` if the user is not following the pubkey
/// - `Err(...)` if not logged in or pubkey is invalid
pub async fn is_following(pubkey: String) -> std::result::Result<bool, String> {
    let normalized_pubkey = crate::utils::nips::nip19::normalize_pubkey(&pubkey)?;
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let contacts = fetch_contacts(current_pubkey).await?;
    Ok(contacts.contains(&normalized_pubkey))
}
/// Batch follow multiple users in a single contact list publish.
/// Returns the number of newly followed users (skips already-followed).
pub async fn follow_users_batch(
    pubkeys_to_follow: Vec<String>,
) -> std::result::Result<usize, String> {
    let with_hints = pubkeys_to_follow
        .into_iter()
        .map(|pk| (pk, None))
        .collect();
    follow_users_batch_with_hints(with_hints).await
}

/// Batch follow multiple users in a single contact list publish, preserving
/// optional NIP-02 relay hints (e.g. from NIP-51 Follow Packs).
/// Returns the number of newly followed users (skips already-followed).
pub async fn follow_users_batch_with_hints(
    targets_with_hints: Vec<(String, Option<String>)>,
) -> std::result::Result<usize, String> {
    if targets_with_hints.is_empty() {
        return Ok(0);
    }
    let mut seen = std::collections::HashSet::new();
    let mut targets: Vec<(nostr::key::PublicKey, Option<String>)> = Vec::new();
    for (pk, hint) in targets_with_hints {
        match crate::utils::nips::nip19::normalize_pubkey(&pk).and_then(|normalized| {
            nostr::key::PublicKey::from_hex(&normalized).map_err(|e| e.to_string())
        }) {
            Ok(target) => {
                if seen.insert(target) {
                    let clean_hint = hint
                        .map(|h| h.trim().to_string())
                        .filter(|h| crate::stores::relay::coverage::is_connectable_relay_url(h));
                    targets.push((target, clean_hint));
                }
            }
            Err(e) => log::warn!("Skipping invalid pubkey '{}': {}", pk, e),
        }
    }
    if targets.is_empty() {
        return Ok(0);
    }
    let make_tag = |pk: nostr::key::PublicKey, hint: Option<String>| -> nostr::event::Tag {
        match hint {
            Some(relay_url) => nostr::event::Tag::custom("p", [pk.to_hex(), relay_url]),
            None => nostr::event::Tag::public_key(pk),
        }
    };
    let mut iter = targets.into_iter();
    let (first_pk, first_hint) = iter.next().unwrap();
    let mut mutation = ListMutation::add_tag_unless(make_tag(first_pk, first_hint), move |tag| {
        tag_names_contact(tag, &first_pk)
    });
    for (target, hint) in iter {
        mutation = mutation.and_add_tag_unless(make_tag(target, hint), move |tag| {
            tag_names_contact(tag, &target)
        });
    }
    let before = fetch_contacts_count().await;
    let published = mutate_contacts(mutation).await?;
    if !published.changed {
        return Ok(0);
    }
    let after = published
        .tags
        .iter()
        .filter(|tag| tag.kind() == "p")
        .count();
    Ok(after.saturating_sub(before))
}

/// Number of entries in the current user's contact list, as last cached
/// (0 when not cached or signed out).
async fn fetch_contacts_count() -> usize {
    let Some(pubkey) = crate::stores::auth_store::get_pubkey() else {
        return 0;
    };
    fetch_contacts(pubkey).await.map(|contacts| contacts.len()).unwrap_or(0)
}

/// Pre-populate CONTACTS_CACHE from the SDK database (no network).
///
/// Called at login (`warmup_profiles_from_db`) so that `is_following` is
/// instant on the first profile view of a session. Without this, the first
/// `fetch_contacts` call for the current user blocks up to 5s on a relay
/// round-trip, leaving the Follow button in the wrong state.
///
/// Only stores pubkeys (no relay_url/petname) — sufficient for `is_following`.
/// The full enriched contacts are fetched later by `warmup_profiles_from_network`.
pub fn warm_contacts_cache(pubkey: &str, contact_pubkeys: Vec<String>) {
    if contact_pubkeys.is_empty() {
        return;
    }
    // Don't clobber richer existing data: if the cache already holds enriched
    // contacts (with relay_url/petname) for this user — e.g. after a re-login
    // without full logout where the network fetch already enriched the cache —
    // skip the pubkey-only warmup.
    {
        let cache = get_contacts_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(existing) = cache.as_ref()
            && existing.pubkey == pubkey
                && existing
                    .contacts
                    .iter()
                    .any(|c| c.relay_url.is_some() || c.petname.is_some())
            {
                return;
            }
    }
    let enriched: Vec<EnrichedContact> = contact_pubkeys
        .into_iter()
        .map(EnrichedContact::new)
        .collect();
    let count = enriched.len();
    let mut cache = get_contacts_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *cache = Some(CachedContacts {
        pubkey: pubkey.to_string(),
        contacts: enriched,
        cached_at: universal_time::Instant::now(),
        last_refresh_spawned: None,
    });
    log::info!("Pre-populated CONTACTS_CACHE with {} contacts from SDK DB", count);
}
