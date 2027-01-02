//! Relay admission policy.
//!
//! Runs inside the SDK's relay connection tasks, i.e. on raw tokio threads
//! where Dioxus signals cannot be read (`Runtime::current()` is
//! thread-local). Everything it needs from the app's reactive state is
//! therefore mirrored into lock-guarded statics by [`refresh_relay_mirrors`],
//! which runs on the Dioxus runtime whenever the relay configuration changes.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{LazyLock, RwLock};
use nostr_sdk::error::Error as SdkError;
use nostr_sdk::policy::{AdmitPolicy, AdmitStatus};
use nostr_sdk::prelude::*;

/// Default maximum accepted `content` length, in bytes.
const MAX_CONTENT_BYTES: usize = 100_000;
/// Maximum accepted `content` length for long-form, patch, encrypted-state, and
/// MLS event kinds (articles, wikis, NIPs, git patches, NIP-78 prefs blobs,
/// NIP-37 drafts, NIP-60 token events, NIP-59 envelopes, Marmot MLS events).
const LARGE_CONTENT_BYTES: usize = 512_000;
/// Default maximum accepted number of tags (aligned with nostr-sdk default).
const MAX_TAGS: usize = 2_000;
/// Maximum tags for NIP-51 lists/sets, follow packs, NIP-29 member lists,
/// NIP-34 repo states, and NKBIP publication/directory indexes.
const LARGE_LIST_MAX_TAGS: usize = 5_000;
/// Maximum tags for kind-3 ContactList (matches nostr-sdk's built-in 10,000 cap).
const CONTACT_LIST_MAX_TAGS: usize = 10_000;
/// Default maximum accepted size of the whole event (content plus tags), in bytes.
const MAX_SERIALIZED_BYTES: usize = 1024 * 1024;
/// Maximum accepted size for large-list and long-form/encrypted kinds, in bytes.
const LARGE_SERIALIZED_BYTES: usize = 2 * 1024 * 1024;

fn is_large_list_kind(kind: Kind) -> bool {
    let k = kind.as_u16();
    matches!(
        k,
        10_000..=10_100
            | 30_000..=30_015
            | 30_040
            | 30_042..=30_045
            | 30_392..=30_395
            | 30_618
            | 39_001
            | 39_002
            | 39_089
    )
}

fn is_large_content_kind(kind: Kind) -> bool {
    let k = kind.as_u16();
    matches!(
        k,
        13
            | 443
            | 445
            | 1_059
            | 1_617
            | 1_618
            | 1_987
            | 7_375
            | 17_375
            | 30_023
            | 30_024
            | 30_041
            | 30_078
            | 30_406
            | 30_443
            | 30_817
            | 30_818
            | 31_234
    ) || is_large_list_kind(kind)
}

/// Per-kind maximum tag count shared between [`relay_limits`] and [`NostrBlueAdmissionPolicy`].
pub fn max_tags_for_kind(kind: Kind) -> usize {
    if kind == Kind::ContactList {
        CONTACT_LIST_MAX_TAGS
    } else if is_large_list_kind(kind) {
        LARGE_LIST_MAX_TAGS
    } else {
        MAX_TAGS
    }
}

/// Per-kind maximum content length in bytes.
pub fn max_content_bytes_for_kind(kind: Kind) -> usize {
    if is_large_content_kind(kind) {
        LARGE_CONTENT_BYTES
    } else {
        MAX_CONTENT_BYTES
    }
}

/// Per-kind maximum total event size in bytes.
pub fn max_serialized_bytes_for_kind(kind: Kind) -> usize {
    if kind == Kind::ContactList || is_large_content_kind(kind) {
        LARGE_SERIALIZED_BYTES
    } else {
        MAX_SERIALIZED_BYTES
    }
}

/// Build SDK-level [`RelayLimits`] enforced *before* signature verification so
/// oversized wire frames and excessive tag arrays are dropped cheaply while
/// legitimate large contact lists, NIP-51 lists, long-form articles, patches,
/// and encrypted blobs pass.
///
/// `events.max_size` and `max_size_per_kind` are intentionally left unset:
/// `nostr-sdk 0.45`'s `RelayInner::handle_event_msg` implements them by
/// re-serializing every incoming event with `event.as_json().len()`. Tightening
/// `messages.max_size` to `LARGE_SERIALIZED_BYTES` bounds raw WebSocket frames
/// *before* JSON parsing, while `admit_event_size_limits` enforces per-kind
/// byte caps without JSON allocation via `approximate_size(event)`.
pub fn relay_limits() -> nostr_sdk::relay::RelayLimits {
    let mut events = nostr_sdk::relay::RelayEventLimits {
        max_size: None,
        max_num_tags: Some(MAX_TAGS as u16),
        ..Default::default()
    };
    events = events.set_max_num_tags_per_kind(Kind::ContactList, Some(CONTACT_LIST_MAX_TAGS as u16));
    for k in [
        13u16, 443, 445, 1_059, 1_617, 1_618, 1_987, 7_375, 17_375, 30_023, 30_024, 30_040,
        30_041, 30_078, 30_406, 30_443, 30_618, 30_817, 30_818, 31_234, 39_001, 39_002, 39_089,
    ] {
        let kind = Kind::from(k);
        if is_large_list_kind(kind) {
            events = events.set_max_num_tags_per_kind(kind, Some(LARGE_LIST_MAX_TAGS as u16));
        }
    }
    for k in (10_000u16..=10_100)
        .chain(30_000u16..=30_015)
        .chain(30_042u16..=30_045)
        .chain(30_392u16..=30_395)
    {
        let kind = Kind::from(k);
        events = events.set_max_num_tags_per_kind(kind, Some(LARGE_LIST_MAX_TAGS as u16));
    }
    nostr_sdk::relay::RelayLimits {
        messages: nostr_sdk::relay::RelayMessageLimits {
            max_size: Some(LARGE_SERIALIZED_BYTES as u32),
        },
        events,
    }
}

/// The relays the client may authenticate to (NIP-42 AUTH).
///
/// AUTH discloses the user's pubkey to the relay, so it is answered only for
/// relays the user or the app itself chose: the app's default relays, the
/// app's indexer defaults (the directory service the user's own profile is
/// advertised through), and the relays in the user's own NIP-65, DM-inbox
/// and indexer lists. A relay the pool merely reached — through an event's
/// relay hint or the gossip engine — never receives an AUTH answer.
static AUTH_APPROVED_RELAYS: LazyLock<RwLock<HashSet<String>>> =
    LazyLock::new(|| RwLock::new(HashSet::new()));

/// Relays dynamically approved for NIP-42 AUTH during the current session
/// (e.g. joined NIP-29 group host relays or user-approved private relays).
static DYNAMIC_AUTH_APPROVED: LazyLock<RwLock<HashSet<String>>> =
    LazyLock::new(|| RwLock::new(HashSet::new()));

/// High-level reason why nostr.blue connected to a relay, surfaced in the
/// Tier-3 NIP-42 AUTH banner so users know *why* a relay is requesting their
/// identity before clicking Allow Once / Always / Never (`A8`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AuthRelayPurpose {
    UserRelay,
    DmInbox,
    Outbox,
    Group,
    MarmotGroup,
    Search,
    Indexer,
    Attestation,
    Radio,
    Livestream,
    P2p,
    Ephemeral,
    #[default]
    Unknown,
}

impl AuthRelayPurpose {
    /// Human-readable label rendered in the NIP-42 authorization banner.
    pub fn label(self) -> &'static str {
        match self {
            Self::UserRelay => "Your Relay List (NIP-65)",
            Self::DmInbox => "DM Inbox (NIP-17)",
            Self::Outbox => "Author Outbox",
            Self::Group => "NIP-29 Group",
            Self::MarmotGroup => "Marmot Encrypted Group",
            Self::Search => "Search Relay (NIP-50)",
            Self::Indexer => "Profile / Relay Directory",
            Self::Attestation => "Attestations Relay",
            Self::Radio => "Internet Radio Relay",
            Self::Livestream => "Livestream Specialty Relay",
            Self::P2p => "Mostro P2P Exchange",
            Self::Ephemeral => "On-Demand Event Lookup",
            Self::Unknown => "External Relay",
        }
    }

    /// Priority used when multiple subsystems touch the same relay URL:
    /// higher-priority user-configured purposes win over transient lookups.
    fn priority(self) -> u8 {
        match self {
            Self::UserRelay => 90,
            Self::DmInbox => 85,
            Self::Group => 80,
            Self::MarmotGroup => 80,
            Self::P2p => 75,
            Self::Search => 60,
            Self::Attestation => 55,
            Self::Radio => 55,
            Self::Livestream => 55,
            Self::Indexer => 50,
            Self::Outbox => 40,
            Self::Ephemeral => 20,
            Self::Unknown => 0,
        }
    }
}

/// Configured relay purposes rebuilt wholesale on every [`refresh_relay_mirrors`]
/// call so removing a relay from NIP-65 / DM / search / indexer lists immediately
/// drops its stale `UserRelay` / `DmInbox` label.
static CONFIGURED_RELAY_PURPOSES: LazyLock<RwLock<HashMap<String, AuthRelayPurpose>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// Runtime-discovered relay purposes (outbox, NIP-29 groups, P2P, attestations,
/// ephemeral lookups) accumulated during the session and cleared on logout.
static DYNAMIC_RELAY_PURPOSES: LazyLock<RwLock<HashMap<String, AuthRelayPurpose>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

fn insert_purpose_by_priority(
    map: &mut HashMap<String, AuthRelayPurpose>,
    url: &str,
    purpose: AuthRelayPurpose,
) {
    let key = relay_key(url);
    if key.is_empty() || purpose == AuthRelayPurpose::Unknown {
        return;
    }
    let keep_existing = map
        .get(&key)
        .is_some_and(|existing| existing.priority() > purpose.priority());
    if !keep_existing {
        map.insert(key, purpose);
    }
}

/// Record the runtime connection purpose for `url`, preserving higher-priority
/// purposes when multiple subsystems reference the same relay.
pub fn record_relay_purpose(url: &str, purpose: AuthRelayPurpose) {
    let mut map = DYNAMIC_RELAY_PURPOSES
        .write()
        .unwrap_or_else(|p| p.into_inner());
    insert_purpose_by_priority(&mut map, url, purpose);
}

/// Look up the recorded connection purpose for `url` (`Unknown` if unrecorded),
/// taking the higher-priority match across configured and runtime purposes.
pub fn relay_purpose(url: &str) -> AuthRelayPurpose {
    let key = relay_key(url);
    let configured = read(&CONFIGURED_RELAY_PURPOSES)
        .get(&key)
        .copied()
        .unwrap_or(AuthRelayPurpose::Unknown);
    let dynamic = read(&DYNAMIC_RELAY_PURPOSES)
        .get(&key)
        .copied()
        .unwrap_or(AuthRelayPurpose::Unknown);
    if configured.priority() >= dynamic.priority() {
        configured
    } else {
        dynamic
    }
}

/// Clear all recorded relay purposes (called on logout/account switch).
pub fn clear_relay_purposes() {
    CONFIGURED_RELAY_PURPOSES
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
    DYNAMIC_RELAY_PURPOSES
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
}

/// Mirror of the user's NIP-51 blocked relay list, consulted on connection.
static BLOCKED_RELAYS_MIRROR: LazyLock<RwLock<HashSet<String>>> =
    LazyLock::new(|| RwLock::new(HashSet::new()));

/// Runtime-free mirror of the user's device-local relay list (`LOCAL_RELAYS`),
/// consulted by the main-pool SOCKS5 proxy bypass and `is_connectable_relay_url`
/// on raw tokio SDK threads without a Dioxus runtime.
static LOCAL_RELAYS_MIRROR: LazyLock<RwLock<HashSet<String>>> =
    LazyLock::new(|| RwLock::new(HashSet::new()));

/// Canonical key for relay-set membership: the WHATWG URL normalization
/// (lowercased scheme and host), with the path-only trailing slash removed —
/// the SDK's `RelayUrl` keeps `wss://host/` and `wss://host` distinct, and
/// both spellings appear in relay lists. Falls back to a trimmed,
/// slash-stripped, lowercased form for unparsable values.
pub fn relay_key(url: &str) -> String {
    let normalized = url::Url::parse(url)
        .map(|parsed| parsed.to_string())
        .unwrap_or_else(|_| url.trim().to_string());
    normalized.trim_end_matches('/').to_string()
}

fn read<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Whether `relay_url` is on the user's NIP-51 blocked relay list.
pub fn is_blocked_relay(relay_url: &RelayUrl) -> bool {
    read(&BLOCKED_RELAYS_MIRROR).contains(&relay_key(relay_url.as_str()))
}

/// Whether `url` matches an explicitly user-configured entry in `LOCAL_RELAYS`.
/// Runtime-free and safe to call from raw tokio SDK threads (proxy / admit policy).
pub fn is_configured_local_relay(url: &str) -> bool {
    let key = relay_key(url);
    !key.is_empty() && read(&LOCAL_RELAYS_MIRROR).contains(&key)
}

/// Synchronize the runtime-free `LOCAL_RELAYS` mirror immediately (called on boot
/// cache load and Settings writes before the async reactive mirror loop ticks).
pub fn set_local_relays_mirror(urls: &[String]) {
    let next: HashSet<String> = urls
        .iter()
        .map(|url| relay_key(url))
        .filter(|key| !key.is_empty())
        .collect();
    *LOCAL_RELAYS_MIRROR
        .write()
        .unwrap_or_else(|p| p.into_inner()) = next;
}

/// Whether `relay_url` is in Tier 1 (user's own configured relay lists, joined
/// NIP-29 group relays, or default fallback when the user has no list).
pub fn is_tier1_auto_approved(relay_url: &RelayUrl) -> bool {
    let key = relay_key(relay_url.as_str());
    if read(&BLOCKED_RELAYS_MIRROR).contains(&key) {
        return false;
    }
    read(&AUTH_APPROVED_RELAYS).contains(&key) || read(&DYNAMIC_AUTH_APPROVED).contains(&key)
}

/// Whether `relay_url` is already auto-approved for NIP-42 AUTH without
/// requiring an interactive Tier 3 user prompt (Tier 1 or persisted `Always` /
/// session `Once`, and not blocked / persisted `Never`).
pub fn is_auto_approved_for_auth(relay_url: &RelayUrl) -> bool {
    if is_blocked_relay(relay_url)
        || crate::stores::relay::auth_coordinator::is_user_denied_always(relay_url)
    {
        return false;
    }
    is_tier1_auto_approved(relay_url)
        || crate::stores::relay::auth_coordinator::is_user_preapproved(relay_url)
}

/// Dynamically approve a relay URL for NIP-42 AUTH for the current session
/// (for example, a joined NIP-29 group relay). Blocked relays are never
/// authenticated to regardless.
pub fn approve_auth_relay(url: &str) {
    let key = relay_key(url);
    if !key.is_empty() {
        DYNAMIC_AUTH_APPROVED
            .write()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key);
    }
}

/// Clear all dynamically approved AUTH relays (logout/session reset).
pub fn clear_dynamic_auth_relays() {
    DYNAMIC_AUTH_APPROVED
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
}

/// Whether `relay_url` is on the user's blocked list.
fn is_blocked(relay_url: &RelayUrl) -> bool {
    read(&BLOCKED_RELAYS_MIRROR).contains(&relay_key(relay_url.as_str()))
}

/// Rebuild the relay mirrors (approved-for-AUTH and blocked) from the current
/// relay configuration.
///
/// Reads Dioxus signals, so it must run on the Dioxus runtime. Called after
/// the user's relays are applied, after a pool reset, and at logout — the
/// approved set stays empty while signed out, and falls back to app defaults
/// only after `USER_RELAYS_APPLIED` confirms the signed-in user has not
/// published their own NIP-65 / DM relay list.
pub fn refresh_relay_mirrors() {
    use dioxus::prelude::ReadableExt;

    let mut approved: HashSet<String> = HashSet::new();
    let mut configured_purposes: HashMap<String, AuthRelayPurpose> = HashMap::new();
    // Subscribing reads: inside [`spawn_relay_mirror_sync`] they register the
    // reactive context for every signal consulted here.
    let signed_in = *crate::stores::nostr_client::HAS_SIGNER.read();
    let user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
    let user_metadata = crate::stores::relay::nip65::USER_RELAY_METADATA.read();
    let indexer_relays = crate::stores::relay::nip65::INDEXER_RELAYS.read();
    let outbox_relays = crate::stores::relay::nip65::OUTBOX_RELAYS.read();
    let trusted_relays = crate::stores::relay::nip65::TRUSTED_RELAYS.read();
    let favorite_relays = crate::stores::relay::nip65::FAVORITE_RELAYS.read();
    let search_relays = crate::stores::relay::nip65::SEARCH_RELAYS.read();
    let local_relays = crate::stores::relay::nip65::LOCAL_RELAYS.read();

    if signed_in {
        let has_user_nip65 = user_metadata
            .as_ref()
            .is_some_and(|m| m.updated_at > 0 && !m.relays.is_empty());
        let has_user_dm_relays = user_metadata
            .as_ref()
            .is_some_and(|m| m.dm_relays_updated_at > 0 && !m.dm_relays.is_empty());
        if let Some(metadata) = user_metadata.as_ref() {
            if metadata.updated_at > 0 {
                for relay in &metadata.relays {
                    approved.insert(relay_key(&relay.url));
                    insert_purpose_by_priority(
                        &mut configured_purposes,
                        &relay.url,
                        AuthRelayPurpose::UserRelay,
                    );
                }
            }
            if metadata.dm_relays_updated_at > 0 {
                for url in &metadata.dm_relays {
                    approved.insert(relay_key(url));
                    insert_purpose_by_priority(
                        &mut configured_purposes,
                        url,
                        AuthRelayPurpose::DmInbox,
                    );
                }
            }
        }
        // Only fall back to default NIP-65 / DM relays for Tier-1 NIP-42 AUTH
        // auto-approval AFTER `USER_RELAYS_APPLIED` confirms the user's own
        // NIP-65, DM, and blocked relay lists have been applied (`W3-P1-04`).
        if !has_user_nip65 && user_relays_applied {
            for url in crate::stores::relay::pool::DEFAULT_RELAYS {
                approved.insert(relay_key(url));
                insert_purpose_by_priority(
                    &mut configured_purposes,
                    url,
                    AuthRelayPurpose::UserRelay,
                );
            }
        }
        if !has_user_dm_relays && user_relays_applied {
            for url in crate::stores::relay::nip65::DEFAULT_DM_RELAYS {
                approved.insert(relay_key(url));
                insert_purpose_by_priority(
                    &mut configured_purposes,
                    url,
                    AuthRelayPurpose::DmInbox,
                );
            }
        }
        // Only auto-approve custom user-configured indexers (kind 10086);
        // hardcoded default indexers require explicit Tier-3 approval if they
        // ever challenge with NIP-42 AUTH (`A8`).
        for url in crate::stores::relay::nip65::DEFAULT_INDEXER_RELAYS {
            insert_purpose_by_priority(&mut configured_purposes, url, AuthRelayPurpose::Indexer);
        }
        if !indexer_relays.is_empty() {
            for url in indexer_relays.iter() {
                approved.insert(relay_key(url));
                insert_purpose_by_priority(
                    &mut configured_purposes,
                    url,
                    AuthRelayPurpose::Indexer,
                );
            }
        }
        // Kind 10013 private outbox relays (drafts, private storage),
        // Kind 10089 trusted relays, Kind 10012 favorite relays,
        // user-configured Kind 10007 search relays (excluding observer-capable
        // WoT relays, which accept explicit `observer:<hex>` lenses without
        // needing NIP-42 AUTH), and local user-configured relays.
        for url in outbox_relays.iter() {
            approved.insert(relay_key(url));
            insert_purpose_by_priority(&mut configured_purposes, url, AuthRelayPurpose::UserRelay);
        }
        for url in trusted_relays.iter() {
            approved.insert(relay_key(url));
            insert_purpose_by_priority(&mut configured_purposes, url, AuthRelayPurpose::UserRelay);
        }
        let favorite_is_user_list =
            crate::stores::relay::nip65::is_favorite_relays_user_configured();
        for url in favorite_relays.iter() {
            if favorite_is_user_list {
                approved.insert(relay_key(url));
                insert_purpose_by_priority(&mut configured_purposes, url, AuthRelayPurpose::UserRelay);
            }
        }
        for url in crate::stores::relay::nip65::DEFAULT_SEARCH_RELAYS {
            insert_purpose_by_priority(&mut configured_purposes, url, AuthRelayPurpose::Search);
        }
        let search_is_user_list =
            crate::stores::relay::nip65::is_search_relays_user_configured();
        for url in search_relays.iter() {
            insert_purpose_by_priority(&mut configured_purposes, url, AuthRelayPurpose::Search);
            if search_is_user_list
                && !crate::stores::relay::nip11_info::supports_wot_observer(url)
            {
                approved.insert(relay_key(url));
            }
        }
        for url in local_relays.iter() {
            approved.insert(relay_key(url));
            insert_purpose_by_priority(&mut configured_purposes, url, AuthRelayPurpose::UserRelay);
        }
    } else {
        // Signed-out sessions have no signer and must leave `AUTH_APPROVED_RELAYS`
        // empty (`W3-P1-04`), recording purpose labels only.
        for url in crate::stores::relay::pool::DEFAULT_RELAYS {
            insert_purpose_by_priority(&mut configured_purposes, url, AuthRelayPurpose::UserRelay);
        }
        for url in crate::stores::relay::nip65::DEFAULT_INDEXER_RELAYS {
            insert_purpose_by_priority(&mut configured_purposes, url, AuthRelayPurpose::Indexer);
        }
        for url in crate::stores::relay::nip65::DEFAULT_SEARCH_RELAYS {
            insert_purpose_by_priority(&mut configured_purposes, url, AuthRelayPurpose::Search);
        }
    }
    let blocked: HashSet<String> = crate::stores::relay::nip65::BLOCKED_RELAYS
        .read()
        .iter()
        .map(|url| relay_key(url))
        .collect();
    let local_mirror: HashSet<String> = local_relays
        .iter()
        .map(|url| relay_key(url))
        .filter(|key| !key.is_empty())
        .collect();

    *AUTH_APPROVED_RELAYS.write().unwrap_or_else(|p| p.into_inner()) = approved;
    *BLOCKED_RELAYS_MIRROR.write().unwrap_or_else(|p| p.into_inner()) = blocked;
    *LOCAL_RELAYS_MIRROR.write().unwrap_or_else(|p| p.into_inner()) = local_mirror;
    *CONFIGURED_RELAY_PURPOSES
        .write()
        .unwrap_or_else(|p| p.into_inner()) = configured_purposes;
}

/// Keep the relay mirrors in sync with the reactive relay configuration for
/// the lifetime of the current `VirtualDom`: every change to the signed-in
/// state, `USER_RELAYS_APPLIED`, the user's NIP-65 list, the indexer list, or
/// the blocked list rebuilds them.
///
/// Uses a generation-checked `AtomicU64` + RAII `Drop` guard so Android
/// Activity / `VirtualDom` recreation cleanly restarts the sync loop after
/// `VirtualDom::drop` cancels the previous `spawn_forever` task (`W3-P1-03`).
pub fn spawn_relay_mirror_sync() {
    use dioxus::core::ReactiveContext;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_GEN: AtomicU64 = AtomicU64::new(1);
    static RUNNING_GEN: AtomicU64 = AtomicU64::new(0);

    struct RunningGenGuard(u64);
    impl Drop for RunningGenGuard {
        fn drop(&mut self) {
            let _ = RUNNING_GEN.compare_exchange(
                self.0,
                0,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
        }
    }

    let mut my_gen = NEXT_GEN.fetch_add(1, Ordering::SeqCst);
    if my_gen == 0 {
        my_gen = NEXT_GEN.fetch_add(1, Ordering::SeqCst);
    }
    if RUNNING_GEN
        .compare_exchange(0, my_gen, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    let guard = RunningGenGuard(my_gen);
    crate::platform::spawn::spawn_forever_catch_unwind("relay_mirrors", async move {
        let _guard = guard;
        let (context, mut changes) = ReactiveContext::new();
        loop {
            // The refresh reads the relay signals, which subscribes this
            // context to them; any later change wakes the loop.
            context.reset_and_run_in(refresh_relay_mirrors);
            // `Err` means the context's sender is gone (app shutdown).
            if changes.recv().await.is_err() {
                break;
            }
        }
    });
}

/// Approximate serialized size without allocating: content plus every tag
/// item's length.
fn approximate_size(event: &Event) -> usize {
    event
        .tags
        .iter()
        .flat_map(|tag| tag.as_slice())
        .map(|item| item.len())
        .sum::<usize>()
        + event.content.len()
}

/// Shared event size/tag/content admission check used by both
/// [`NostrBlueAdmissionPolicy`] and [`EphemeralAdmissionPolicy`].
///
/// Note (`E12`): `nostr-sdk 0.45.7` already verifies `event.verify_id()` and
/// caches `(EventId -> Signature)` before invoking `admit_event`, so no
/// duplicate SHA-256 hash or 131k-entry signature mirror is needed here.
fn admit_event_size_limits(relay_url: &RelayUrl, event: &Event) -> AdmitStatus {
    let max_content = max_content_bytes_for_kind(event.kind);
    if event.content.len() > max_content {
        log::warn!(
            "Rejected oversized event {} (kind {}) from {} ({} > {} bytes of content)",
            event.id,
            event.kind.as_u16(),
            relay_url,
            event.content.len(),
            max_content,
        );
        return AdmitStatus::rejected("Event content too large");
    }
    let max_tags = max_tags_for_kind(event.kind);
    if event.tags.len() > max_tags {
        log::warn!(
            "Rejected event {} (kind {}) from {} ({} > {} tags)",
            event.id,
            event.kind.as_u16(),
            relay_url,
            event.tags.len(),
            max_tags,
        );
        return AdmitStatus::rejected("Event has too many tags");
    }
    let max_serialized = max_serialized_bytes_for_kind(event.kind);
    let size = approximate_size(event);
    if size > max_serialized {
        log::warn!(
            "Rejected oversized event {} (kind {}) from {} (~{} > {} bytes)",
            event.id,
            event.kind.as_u16(),
            relay_url,
            size,
            max_serialized,
        );
        return AdmitStatus::rejected("Event too large");
    }
    AdmitStatus::success()
}

/// Custom admission policy for nostr.blue
///
/// Gates events by size, refuses connections to blocked relays, and answers
/// NIP-42 AUTH only for approved relays. Event ID/signature verification and
/// NIP-40 expiry are already enforced by `nostr-sdk 0.45.7` before
/// `admit_event` runs; NIP-70 protected events are governed on the publish side
/// only — reading them is never refused.
#[derive(Debug, Default)]
pub struct NostrBlueAdmissionPolicy;

impl AdmitPolicy for NostrBlueAdmissionPolicy {
    fn admit_event<'a>(
        &'a self,
        relay_url: &'a RelayUrl,
        _subscription_id: &'a SubscriptionId,
        event: &'a Event,
    ) -> Pin<Box<dyn Future<Output = Result<AdmitStatus, SdkError>> + Send + 'a>> {
        Box::pin(async move {
            crate::platform::timer::yield_frame_budget_send().await;
            Ok(admit_event_size_limits(relay_url, event))
        })
    }

    fn admit_relay<'a>(
        &'a self,
        relay_url: &'a RelayUrl,
    ) -> Pin<Box<dyn Future<Output = Result<AdmitStatus, SdkError>> + Send + 'a>> {
        Box::pin(async move {
            if is_blocked(relay_url) {
                log::info!("Refused pool insertion for blocked relay {relay_url}");
                return Ok(AdmitStatus::rejected("Relay is blocked"));
            }
            if !crate::stores::relay::coverage::is_connectable_relay_url(relay_url.as_str()) {
                log::debug!("Refused pool insertion for unconnectable relay {relay_url}");
                return Ok(AdmitStatus::rejected("Relay URL is not connectable"));
            }
            Ok(AdmitStatus::success())
        })
    }

    fn admit_connection<'a>(
        &'a self,
        relay_url: &'a RelayUrl,
    ) -> Pin<Box<dyn Future<Output = Result<AdmitStatus, SdkError>> + Send + 'a>> {
        Box::pin(async move {
            if is_blocked(relay_url) {
                log::info!("Refused connection to blocked relay {relay_url}");
                return Ok(AdmitStatus::rejected("Relay is blocked"));
            }
            Ok(AdmitStatus::success())
        })
    }

    fn admit_auth<'a>(
        &'a self,
        relay_url: &'a RelayUrl,
    ) -> Pin<Box<dyn Future<Output = Result<AdmitStatus, SdkError>> + Send + 'a>> {
        Box::pin(async move {
            Ok(crate::stores::relay::auth_coordinator::admit_auth_challenge(relay_url).await)
        })
    }
}

/// Non-interactive admission policy for single-purpose [`crate::stores::nostr_client::ephemeral::ephemeral_client`]
/// instances: enforces the same event-size, blocked-relay, and connectable-URL
/// rules as [`NostrBlueAdmissionPolicy`], while always rejecting NIP-42 AUTH
/// without touching [`crate::stores::relay::auth_coordinator`] or popping UI
/// banners.
#[derive(Debug, Default)]
pub struct EphemeralAdmissionPolicy;

impl AdmitPolicy for EphemeralAdmissionPolicy {
    fn admit_event<'a>(
        &'a self,
        relay_url: &'a RelayUrl,
        _subscription_id: &'a SubscriptionId,
        event: &'a Event,
    ) -> Pin<Box<dyn Future<Output = Result<AdmitStatus, SdkError>> + Send + 'a>> {
        Box::pin(async move {
            crate::platform::timer::yield_frame_budget_send().await;
            Ok(admit_event_size_limits(relay_url, event))
        })
    }

    fn admit_relay<'a>(
        &'a self,
        relay_url: &'a RelayUrl,
    ) -> Pin<Box<dyn Future<Output = Result<AdmitStatus, SdkError>> + Send + 'a>> {
        Box::pin(async move {
            if is_blocked(relay_url) {
                log::info!("Refused ephemeral pool insertion for blocked relay {relay_url}");
                return Ok(AdmitStatus::rejected("Relay is blocked"));
            }
            if !crate::stores::relay::coverage::is_connectable_public_relay_url(relay_url.as_str()) {
                log::debug!("Refused ephemeral pool insertion for non-public/unconnectable relay {relay_url}");
                return Ok(AdmitStatus::rejected("Relay URL is not connectable"));
            }
            Ok(AdmitStatus::success())
        })
    }

    fn admit_connection<'a>(
        &'a self,
        relay_url: &'a RelayUrl,
    ) -> Pin<Box<dyn Future<Output = Result<AdmitStatus, SdkError>> + Send + 'a>> {
        Box::pin(async move {
            if is_blocked(relay_url) {
                log::info!("Refused ephemeral connection to blocked relay {relay_url}");
                return Ok(AdmitStatus::rejected("Relay is blocked"));
            }
            Ok(AdmitStatus::success())
        })
    }

    fn admit_auth<'a>(
        &'a self,
        relay_url: &'a RelayUrl,
    ) -> Pin<Box<dyn Future<Output = Result<AdmitStatus, SdkError>> + Send + 'a>> {
        Box::pin(async move {
            log::debug!("Refused NIP-42 AUTH on ephemeral client for {relay_url}");
            Ok(AdmitStatus::rejected("Ephemeral client does not authenticate"))
        })
    }
}

#[cfg(test)]
pub(crate) fn seed_relays_for_tests(approved: &[&str], blocked: &[&str]) {
    *AUTH_APPROVED_RELAYS
        .write()
        .unwrap_or_else(|p| p.into_inner()) = approved.iter().map(|url| relay_key(url)).collect();
    DYNAMIC_AUTH_APPROVED
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
    *BLOCKED_RELAYS_MIRROR
        .write()
        .unwrap_or_else(|p| p.into_inner()) = blocked.iter().map(|url| relay_key(url)).collect();
}

#[cfg(test)]
pub(crate) fn seed_local_relays_for_tests(local: &[&str]) {
    *LOCAL_RELAYS_MIRROR
        .write()
        .unwrap_or_else(|p| p.into_inner()) = local
        .iter()
        .map(|url| relay_key(url))
        .filter(|key| !key.is_empty())
        .collect();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> NostrBlueAdmissionPolicy {
        NostrBlueAdmissionPolicy
    }

    fn url(value: &str) -> RelayUrl {
        RelayUrl::parse(value).unwrap()
    }

    fn event_with(content: &str, tags: usize) -> Event {
        use nostr::event::FinalizeEvent;
        let keys = nostr::key::Keys::generate();
        let tags: Vec<nostr::event::Tag> = (0..tags)
            .map(|i| nostr::event::Tag::parse(["t", &format!("tag-{i}")]).unwrap())
            .collect();
        nostr::event::EventBuilder::new(Kind::TextNote, content)
            .tags(tags)
            .finalize(&keys)
            .unwrap()
    }

    #[test]
    fn relay_key_normalises_trailing_slashes_and_case() {
        assert_eq!(relay_key("wss://relay.example/"), relay_key("wss://relay.example"));
        assert_eq!(relay_key("WSS://Relay.Example/"), relay_key("wss://relay.example"));
        assert_eq!(relay_key("not a url"), "not a url");
    }

    #[test]
    fn oversized_content_and_tags_are_rejected() {
        let policy = policy();
        let relay = url("wss://relay.example");
        let sub = SubscriptionId::new("test");

        let ok = event_with("hello", 3);
        assert_eq!(
            futures::executor::block_on(policy.admit_event(&relay, &sub, &ok)).unwrap(),
            AdmitStatus::Success
        );

        let big = event_with(&"x".repeat(MAX_CONTENT_BYTES + 1), 0);
        assert_ne!(
            futures::executor::block_on(policy.admit_event(&relay, &sub, &big)).unwrap(),
            AdmitStatus::Success
        );

        let many_tags = event_with("", MAX_TAGS + 1);
        assert_ne!(
            futures::executor::block_on(policy.admit_event(&relay, &sub, &many_tags)).unwrap(),
            AdmitStatus::Success
        );

        // Each tag item is ~10 bytes; two thousand tags stay under the tag cap,
        // but content of MAX_CONTENT_BYTES with 1_000 large tags exceeds 1 MiB.
        let heavy = {
            use nostr::event::FinalizeEvent;
            let keys = nostr::key::Keys::generate();
            let tags: Vec<nostr::event::Tag> = (0..1_000)
                .map(|i| nostr::event::Tag::parse(["t", &format!("{i}-{}", "y".repeat(1_100))]).unwrap())
                .collect();
            nostr::event::EventBuilder::new(Kind::TextNote, "z".repeat(100_000))
                .tags(tags)
                .finalize(&keys)
                .unwrap()
        };
        assert!(approximate_size(&heavy) > MAX_SERIALIZED_BYTES);
        assert_ne!(
            futures::executor::block_on(policy.admit_event(&relay, &sub, &heavy)).unwrap(),
            AdmitStatus::Success
        );
    }

    #[test]
    fn large_contact_lists_and_long_form_kinds_are_admitted() {
        use nostr::event::FinalizeEvent;
        let policy = policy();
        let relay = url("wss://relay.example");
        let sub = SubscriptionId::new("test");
        let keys = nostr::key::Keys::generate();

        // A user following 2,500 accounts must not have their kind-3 list dropped.
        let follow_tags: Vec<nostr::event::Tag> = (0..2_500)
            .map(|i| {
                let hex = format!("{i:064x}");
                nostr::event::Tag::parse(["p", &hex]).unwrap()
            })
            .collect();
        let contact_list = nostr::event::EventBuilder::new(Kind::ContactList, "")
            .tags(follow_tags)
            .finalize(&keys)
            .unwrap();
        assert_eq!(
            futures::executor::block_on(policy.admit_event(&relay, &sub, &contact_list)).unwrap(),
            AdmitStatus::Success
        );

        // Long-form articles and NIP-78 preference blobs > 100 KiB are admitted.
        let big_article = nostr::event::EventBuilder::new(Kind::LongFormTextNote, "a".repeat(200_000))
            .finalize(&keys)
            .unwrap();
        assert_eq!(
            futures::executor::block_on(policy.admit_event(&relay, &sub, &big_article)).unwrap(),
            AdmitStatus::Success
        );

        let big_prefs = nostr::event::EventBuilder::new(Kind::from(30_078), "p".repeat(200_000))
            .finalize(&keys)
            .unwrap();
        assert_eq!(
            futures::executor::block_on(policy.admit_event(&relay, &sub, &big_prefs)).unwrap(),
            AdmitStatus::Success
        );

        // SDK RelayLimits stays aligned with the admission policy while avoiding
        // per-event `event.as_json().len()` re-serialization.
        let limits = relay_limits();
        assert_eq!(limits.messages.max_size, Some(LARGE_SERIALIZED_BYTES as u32));
        assert_eq!(limits.events.get_max_num_tags(&Kind::ContactList), Some(10_000));
        assert_eq!(limits.events.get_max_num_tags(&Kind::TextNote), Some(2_000));
        assert_eq!(limits.events.get_max_size(&Kind::LongFormTextNote), None);
        assert_eq!(limits.events.get_max_size(&Kind::TextNote), None);
        assert_eq!(
            limits.events.get_max_num_tags(&Kind::from(30_392)),
            Some(LARGE_LIST_MAX_TAGS as u16)
        );
    }

    #[test]
    fn protected_events_are_admitted_for_reading() {
        // NIP-70 governs publishing; a protected event from another user is
        // still displayed, never dropped on read.
        use nostr::event::FinalizeEvent;
        let keys = nostr::key::Keys::generate();
        let protected = nostr::event::EventBuilder::new(Kind::TextNote, "protected")
            .tags(vec![nostr::event::Tag::parse(["-"]).unwrap()])
            .finalize(&keys)
            .unwrap();
        assert!(protected.is_protected());
        let relay = url("wss://relay.example");
        let sub = SubscriptionId::new("test");
        assert_eq!(
            futures::executor::block_on(policy().admit_event(&relay, &sub, &protected)).unwrap(),
            AdmitStatus::Success
        );
    }

    #[test]
    fn ephemeral_policy_always_rejects_auth_even_for_approved_relays() {
        let _lock = mirror_lock();
        seed_relays_for_tests(&["wss://default.example/"], &[]);
        let eph = EphemeralAdmissionPolicy;
        assert_ne!(
            futures::executor::block_on(eph.admit_auth(&url("wss://default.example"))).unwrap(),
            AdmitStatus::Success
        );
    }

    /// The two mirror tests seed process-wide statics: run them under one
    /// lock so the parallel test runner cannot interleave the seeds.
    fn mirror_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn auth_is_refused_for_relays_outside_the_approved_set() {
        let _lock = mirror_lock();
        seed_relays_for_tests(&["wss://default.example/"], &["wss://blocked.example"]);
        let policy = policy();

        assert!(is_auto_approved_for_auth(&url("wss://default.example")));
        assert_eq!(
            futures::executor::block_on(policy.admit_auth(&url("wss://default.example"))).unwrap(),
            AdmitStatus::Success
        );
        // A relay reached through an event hint or gossip is not approved.
        assert!(!is_auto_approved_for_auth(&url("wss://hint.example")));
        assert_ne!(
            futures::executor::block_on(policy.admit_auth(&url("wss://hint.example"))).unwrap(),
            AdmitStatus::Success
        );
    }

    #[test]
    fn default_favorite_relays_are_not_tier1_auth_approved_until_user_configured() {
        use dioxus::prelude::*;

        let _lock = mirror_lock();
        fn noop() -> Element {
            rsx! {}
        }
        let mut vdom = VirtualDom::new(noop);
        vdom.rebuild_in_place();
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        *crate::stores::nostr_client::HAS_SIGNER.write() = true;
        *crate::stores::relay::nip65::FAVORITE_RELAYS.write() =
            vec!["wss://default-favorite.example".to_string()];
        crate::stores::relay::nip65::set_favorite_relays_user_configured(false);
        refresh_relay_mirrors();
        assert!(
            !is_tier1_auto_approved(&url("wss://default-favorite.example")),
            "fallback default favorite relays must NOT be Tier-1 auto-approved for NIP-42 AUTH"
        );

        crate::stores::relay::nip65::set_favorite_relays_user_configured(true);
        refresh_relay_mirrors();
        assert!(
            is_tier1_auto_approved(&url("wss://default-favorite.example")),
            "explicitly user-configured kind-10012 favorite relays must be Tier-1 auto-approved"
        );

        // Clean up process-wide statics for subsequent tests.
        *crate::stores::nostr_client::HAS_SIGNER.write() = false;
        *crate::stores::relay::USER_RELAYS_APPLIED.write() = false;
        *crate::stores::relay::nip65::FAVORITE_RELAYS.write() = Vec::new();
        crate::stores::relay::nip65::set_favorite_relays_user_configured(false);
        seed_relays_for_tests(&[], &[]);
    }

    #[test]
    fn signed_out_and_pre_applied_login_do_not_auto_approve_default_relays() {
        use dioxus::prelude::*;

        let _lock = mirror_lock();
        fn noop() -> Element {
            rsx! {}
        }
        let mut vdom = VirtualDom::new(noop);
        vdom.rebuild_in_place();
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        *crate::stores::nostr_client::HAS_SIGNER.write() = false;
        *crate::stores::relay::USER_RELAYS_APPLIED.write() = false;
        *crate::stores::relay::nip65::USER_RELAY_METADATA.write() = None;
        *crate::stores::relay::nip65::BLOCKED_RELAYS.write() = Vec::new();
        clear_dynamic_auth_relays();

        // 1. Signed-out refresh must leave AUTH_APPROVED_RELAYS completely empty.
        refresh_relay_mirrors();
        assert!(
            read(&AUTH_APPROVED_RELAYS).is_empty(),
            "signed-out refresh_relay_mirrors must leave AUTH_APPROVED_RELAYS empty"
        );
        for default_url in crate::stores::relay::pool::DEFAULT_RELAYS {
            assert!(
                !is_tier1_auto_approved(&url(default_url)),
                "signed-out session must not auto-approve default relay {default_url}"
            );
        }

        // 2. Signed-in BEFORE USER_RELAYS_APPLIED must NOT auto-approve DEFAULT_RELAYS or DEFAULT_DM_RELAYS.
        *crate::stores::nostr_client::HAS_SIGNER.write() = true;
        refresh_relay_mirrors();
        for default_url in crate::stores::relay::pool::DEFAULT_RELAYS {
            assert!(
                !is_tier1_auto_approved(&url(default_url)),
                "default relay {default_url} must not be NIP-42 auto-approved before USER_RELAYS_APPLIED"
            );
        }
        for dm_url in crate::stores::relay::nip65::DEFAULT_DM_RELAYS {
            assert!(
                !is_tier1_auto_approved(&url(dm_url)),
                "default DM relay {dm_url} must not be NIP-42 auto-approved before USER_RELAYS_APPLIED"
            );
        }

        // 3. Once USER_RELAYS_APPLIED flips true and user has no custom NIP-65/DM lists,
        //    defaults become Tier-1 approved (unless blocked).
        *crate::stores::relay::USER_RELAYS_APPLIED.write() = true;
        refresh_relay_mirrors();
        for default_url in crate::stores::relay::pool::DEFAULT_RELAYS {
            assert!(
                is_tier1_auto_approved(&url(default_url)),
                "default relay {default_url} should be Tier-1 approved once USER_RELAYS_APPLIED is true with no custom list"
            );
        }
        for dm_url in crate::stores::relay::nip65::DEFAULT_DM_RELAYS {
            assert!(
                is_tier1_auto_approved(&url(dm_url)),
                "default DM relay {dm_url} should be Tier-1 approved once USER_RELAYS_APPLIED is true with no custom DM list"
            );
        }

        // 4. A blocked default relay is still refused even after USER_RELAYS_APPLIED.
        if let Some(first_default) = crate::stores::relay::pool::DEFAULT_RELAYS.first() {
            *crate::stores::relay::nip65::BLOCKED_RELAYS.write() = vec![(*first_default).to_string()];
            refresh_relay_mirrors();
            assert!(
                !is_tier1_auto_approved(&url(first_default)),
                "blocked default relay must never be Tier-1 approved"
            );
        }

        // Clean up process-wide state.
        *crate::stores::nostr_client::HAS_SIGNER.write() = false;
        *crate::stores::relay::USER_RELAYS_APPLIED.write() = false;
        *crate::stores::relay::nip65::USER_RELAY_METADATA.write() = None;
        *crate::stores::relay::nip65::BLOCKED_RELAYS.write() = Vec::new();
        seed_relays_for_tests(&[], &[]);
    }

    #[test]
    fn connections_to_blocked_relays_are_refused() {
        let _lock = mirror_lock();
        seed_relays_for_tests(&[], &["wss://blocked.example/"]);
        let policy = policy();
        assert_ne!(
            futures::executor::block_on(policy.admit_connection(&url("wss://blocked.example")))
                .unwrap(),
            AdmitStatus::Success
        );
        assert_eq!(
            futures::executor::block_on(policy.admit_connection(&url("wss://other.example"))).unwrap(),
            AdmitStatus::Success
        );
    }

    #[test]
    fn admit_relay_blocks_ssrf_and_clearnet_ws_while_allowing_local_and_proxied_onion() {
        let _proxy_lock = crate::stores::nostr_client::proxy_test_lock();
        let _lock = mirror_lock();
        seed_relays_for_tests(&[], &[]);
        seed_local_relays_for_tests(&[]);
        crate::stores::nostr_client::set_proxy_mirror(None);

        let main = policy();
        let eph = EphemeralAdmissionPolicy;

        // Loopback, private, link-local, metadata, and clearnet ws:// must be rejected.
        for bad in [
            "ws://relay.example.com",
            "wss://127.0.0.1:8443",
            "wss://[::1]:8443",
            "wss://localhost:8443",
            "wss://foo.localhost:8443",
            "wss://169.254.169.254/",
            "wss://192.168.1.1/",
            "wss://[::ffff:127.0.0.1]:8443",
        ] {
            assert_ne!(
                futures::executor::block_on(main.admit_relay(&url(bad))).unwrap(),
                AdmitStatus::Success,
                "main policy must reject {bad}"
            );
            assert_ne!(
                futures::executor::block_on(eph.admit_relay(&url(bad))).unwrap(),
                AdmitStatus::Success,
                "ephemeral policy must reject {bad}"
            );
        }

        // Public wss:// is admitted on both policies.
        assert_eq!(
            futures::executor::block_on(main.admit_relay(&url("wss://relay.damus.io"))).unwrap(),
            AdmitStatus::Success
        );
        assert_eq!(
            futures::executor::block_on(eph.admit_relay(&url("wss://relay.damus.io"))).unwrap(),
            AdmitStatus::Success
        );

        // Explicit user LOCAL_RELAYS allowlists the exact relay on the main pool
        // only — never on EphemeralAdmissionPolicy.
        seed_local_relays_for_tests(&["ws://127.0.0.1:7777", "wss://192.168.1.50:8443"]);
        assert_eq!(
            futures::executor::block_on(main.admit_relay(&url("ws://127.0.0.1:7777/"))).unwrap(),
            AdmitStatus::Success
        );
        assert_eq!(
            futures::executor::block_on(main.admit_relay(&url("wss://192.168.1.50:8443"))).unwrap(),
            AdmitStatus::Success
        );
        assert_ne!(
            futures::executor::block_on(eph.admit_relay(&url("ws://127.0.0.1:7777"))).unwrap(),
            AdmitStatus::Success,
            "ephemeral policy must never honor LOCAL_RELAYS bypass"
        );
        assert_ne!(
            futures::executor::block_on(eph.admit_relay(&url("wss://192.168.1.50:8443"))).unwrap(),
            AdmitStatus::Success
        );

        // With a native Tor/SOCKS5 proxy active, ws://*.onion is admitted while
        // clearnet ws:// remains rejected.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let onion_ws = "ws://2jsnlhfnelig5acq6iacydmzdbdmg7xwunm4xl6qwbvzacw4lwrjmlyd.onion";
            assert_ne!(
                futures::executor::block_on(main.admit_relay(&url(onion_ws))).unwrap(),
                AdmitStatus::Success
            );
            crate::stores::nostr_client::set_proxy_mirror(Some("socks5h://127.0.0.1:9050".to_string()));
            assert_eq!(
                futures::executor::block_on(main.admit_relay(&url(onion_ws))).unwrap(),
                AdmitStatus::Success
            );
            assert_ne!(
                futures::executor::block_on(main.admit_relay(&url("ws://relay.example.com"))).unwrap(),
                AdmitStatus::Success,
                "clearnet ws:// must stay rejected even with proxy enabled"
            );
            crate::stores::nostr_client::set_proxy_mirror(None);
        }

        seed_local_relays_for_tests(&[]);
    }
}
