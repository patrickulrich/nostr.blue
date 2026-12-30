//! Hardened NIP-51, Subscribable Mute Sets (`30029`/`10026`), & NBIP-04 Stealth Private Lists Engine
//!
//! Architecture invariants:
//! 1. **Per-list async edit serialization (`ListEditLocks`)** + monotonic `created_at` supersede
//!    so rapid taps never clobber concurrent edits on remote signers (NIP-46/NIP-55).
//! 2. **Write-through `PrivateTagArrayEventCache`** keyed by `event.id` so events we just encrypted
//!    and signed locally never re-prompt the signer for decryption.
//! 3. **Fail-closed local backup guard** in `platform::storage` per `(account_pubkey, list_key)`
//!    plus explicit `DecryptState::Locked | Failed` UI states (never building an edit over an
//!    undecrypted blob).
//! 4. **Private Outbox (`kind 10013`) routing**: encrypted/stealth lists route exclusively to
//!    `OUTBOX_RELAYS` (`STRICT_TARGET`) when configured, or personal non-broadcast write relays
//!    explicitly stripping `BROADCAST_RELAYS` (`10088`).
//! 5. **Spec-compliant NIP-09 deletion**: emits `a` (for addressable 30000-series), `e`, and `k` tags.
//! 6. **Subscribable Mute Sets (`30029`/`10026`)** compiled into an O(N) pure-Rust Aho-Corasick index
//!    with 3-UTF-16-unit floor, 1,000 words/set, and 5,000-word subscribed budget.

use nostrblue_protocol::CompactSortExt;
use crate::platform::timer::sleep_ms;
use crate::platform::timestamp::now_secs;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client;
use crate::stores::publish_queue;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::relay;
use crate::utils::list_encryption::{
    decrypt_private_tags, encrypt_private_tags_for_pubkey_including_empty,
};
use dioxus::prelude::*;
use futures::lock::Mutex as AsyncMutex;
use lru::LruCache;
use nostr::event::{Event, EventBuilder, EventId, Kind, Tag};
use nostr::types::Timestamp;
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostr::nips::nip01::{Coordinate, Nip01Tag};
use nostr::nips::nip19::FromBech32;
use nostrblue_protocol::close_friends::{CLOSE_FRIENDS_D_TAG, KIND_FOLLOW_SET};
use nostrblue_protocol::hidden_words::{
    normalize_muted_word, parse_mute_set_event, parse_subscribed_mute_set_coords,
    CompiledHiddenWordIndex, HiddenWordMatch, MuteSetRecord, KIND_MUTE_SET,
    KIND_SUBSCRIBED_MUTE_SETS, MAX_WORDS_PER_SET,
};
use nostrblue_protocol::list_kinds::{
    count_raw_item_tags, is_addressable_list_kind, is_singleton_list_kind, list_category_for_kind,
    list_kind_spec, ListCategory, CONTROL_CENTER_LIST_KINDS, KIND_PINNED_NOTES,
    KIND_PRIVATE_OUTBOX, KIND_STEALTH_PRIVATE_LIST, NAMED_PEOPLE,
};
use nostrblue_protocol::private_lists::{
    extract_stealth_uuid, is_stealth_list_d_tag, parse_stealth_payload, serialize_stealth_payload,
    stealth_d_tag, StealthPrivateListPayload,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::Duration;

/// Privacy mode chosen when creating a list in Option A Hybrid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListPrivacyMode {
    /// Standard public NIP-51 list (all tags public).
    Public,
    /// Interoperable NIP-51 private list (public `d`/`title`, NIP-44 encrypted `.content` tags).
    InteroperablePrivate,
    /// Optional NBIP-04 Stealth encrypted list (`kind 30078`, opaque random UUID `d` tag,
    /// hides list name, description, category, and items inside NIP-44 ciphertext).
    StealthEncrypted,
}

/// Decryption status for private list contents (fail-closed editing guard).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecryptState {
    Plaintext,
    Decrypted,
    Locked,
    Failed(String),
}

/// Unified parsed list record managed by the `/lists` Control Center.
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedList {
    /// Canonical store key (`"<kind>:<d_tag>"` or `"30078:nostr.blue/private-list/<uuid>"`).
    pub key: String,
    /// Wire event kind (`30000`, `10003`, `30029`, or `30078` for Stealth lists).
    pub kind: u16,
    /// Logical NIP-51 kind (equals `kind` for standard lists; inner `listKind` for Stealth `30078`).
    pub logical_kind: u16,
    pub d_tag: String,
    pub event_id: String,
    pub pubkey: String,
    pub title: String,
    pub description: String,
    pub image: Option<String>,
    /// Public item tags verbatim (excluding metadata tags `d`/`title`/`name`/`description`/`image`/`alt`).
    pub public_tags: Vec<Vec<String>>,
    /// Decrypted private item tags verbatim (for NIP-51 `.content` or Stealth `30078`).
    pub private_tags: Vec<Vec<String>>,
    /// True when stored as NBIP-04 Stealth `kind 30078` (list name & category hidden from relays).
    pub is_stealth: bool,
    /// True when parsed from a newer future schema version (must not overwrite).
    pub read_only: bool,
    pub decrypt_state: DecryptState,
    pub created_at: u64,
    pub raw_event: Event,
}

/// Whether `(kind, d_tag)` is the reserved encrypted Close Friends list
/// (`kind:30000`, `d="close-friends"`), which must never be edited, made public,
/// or deleted through generic NIP-51 Lists UI.
pub fn is_reserved_close_friends_list(kind: u16, d_tag: &str) -> bool {
    kind == KIND_FOLLOW_SET && d_tag == CLOSE_FRIENDS_D_TAG
}

/// Whether `kind` is strictly private-only (items MUST remain encrypted in `.content`;
/// adding or moving items to public tags is forbidden).
pub fn is_private_only_list_kind(kind: u16) -> bool {
    matches!(kind, KIND_PRIVATE_OUTBOX | KIND_SUBSCRIBED_MUTE_SETS)
}

/// Whether `kind` is strictly public-only (items MUST remain public tags;
/// encrypting items privately in `.content` is forbidden).
pub fn is_public_only_list_kind(kind: u16) -> bool {
    kind == KIND_PINNED_NOTES
        || kind == KIND_MUTE_SET
        || list_kind_spec(kind).is_some_and(|spec| !spec.supports_private_items)
}

impl ParsedList {
    pub fn category(&self) -> ListCategory {
        list_category_for_kind(self.logical_kind)
    }

    pub fn is_close_friends(&self) -> bool {
        !self.is_stealth && is_reserved_close_friends_list(self.kind, &self.d_tag)
    }

    pub fn is_private_only(&self) -> bool {
        self.is_stealth || self.is_close_friends() || is_private_only_list_kind(self.kind)
    }

    pub fn is_public_only(&self) -> bool {
        !self.is_stealth && is_public_only_list_kind(self.kind)
    }

    /// Whether items may be toggled between Public and Encrypted Private storage.
    pub fn allows_privacy_toggle(&self) -> bool {
        !self.is_private_only() && !self.is_public_only()
    }

    pub fn total_item_count(&self) -> usize {
        count_raw_item_tags(&self.public_tags) + count_raw_item_tags(&self.private_tags)
    }

    pub fn has_private_items(&self) -> bool {
        self.is_stealth || !self.private_tags.is_empty() || !self.raw_event.content.is_empty()
    }

    /// Collision-free URL identifier for `Route::ListDetail { identifier }`.
    pub fn route_identifier(&self) -> String {
        if self.is_stealth
            && let Some(uuid) = extract_stealth_uuid(&self.d_tag)
        {
            return format!("private:{uuid}");
        }
        if is_addressable_list_kind(self.kind)
            && let Ok(pk) = PublicKey::from_hex(&self.pubkey)
            && let Ok(naddr) =
                nostr::nips::nip19::ToBech32::to_bech32(&Coordinate::new(Kind::from(self.kind), pk).identifier(&self.d_tag))
        {
            return naddr;
        }
        format!("{}:{}", self.kind, self.d_tag)
    }

    pub fn is_singleton(&self) -> bool {
        !self.is_stealth && is_singleton_list_kind(self.kind)
    }
}

/// Summary of an inactive or deleted/vanished account for `/lists/quiet-follows`.
#[derive(Clone, Debug, PartialEq)]
pub struct QuietFollowCandidate {
    pub pubkey: String,
    pub last_activity_at: Option<u64>,
    pub is_vanished: bool,
    pub days_quiet: Option<u64>,
}

/// Summary of deleted or vanished entries detected inside a list (powers `DeletedItemsBanner`).
#[derive(Clone, Debug, PartialEq)]
pub struct DeletedListItem {
    pub tag_kind: String,
    pub value: String,
    pub is_private: bool,
    pub reason: String,
}

// ── Reactive Globals (ALL registered in `account_reset.rs`) ──────────────

/// O(1) reactive entity store of all parsed lists for the signed-in account.
pub static USER_LISTS_STORE: GlobalEntityStore<String, ParsedList> =
    Global::new(|| EntityMap::new(500));

/// Monotonic version bumped whenever `USER_LISTS_STORE` changes.
pub static LISTS_VERSION: GlobalSignal<u64> = GlobalSignal::new(|| 0);

/// Subscribed `kind 30029` Mute Sets hydrated from the user's encrypted `kind 10026`.
pub static SUBSCRIBED_MUTE_SETS: GlobalSignal<Vec<MuteSetRecord>> = GlobalSignal::new(Vec::new);

/// Ordered `30029:<pk>:<d>` coordinates stored in the user's encrypted `kind 10026`.
pub static SUBSCRIBED_MUTE_SET_COORDS: GlobalSignal<Vec<String>> = GlobalSignal::new(Vec::new);

/// Monotonic version bumped whenever the compiled hidden-words Aho-Corasick index updates.
pub static MUTE_SET_INDEX_VERSION: GlobalSignal<u64> = GlobalSignal::new(|| 0);

// ── Internal concurrency & write-through caches ──────────────────────────

/// Per-list async mutexes preventing concurrent edit races on remote signers.
static LIST_EDIT_LOCKS: LazyLock<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Tracks the last signed `created_at` per list key to guarantee strictly increasing timestamps.
static LAST_SIGNED_CREATED_AT: LazyLock<Mutex<HashMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Write-through cache (`event_id_hex -> decrypted tag arrays`) avoiding redundant signer decrypt prompts.
static PRIVATE_TAG_CACHE: LazyLock<Mutex<LruCache<String, Vec<Vec<String>>>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(500).unwrap())));

/// Write-through cache for NBIP-04 Stealth payloads (`event_id_hex -> StealthPrivateListPayload`).
static STEALTH_PAYLOAD_CACHE: LazyLock<Mutex<LruCache<String, StealthPrivateListPayload>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(200).unwrap())));

/// Compiled O(N) Aho-Corasick hidden-word automaton for subscribed `kind 30029` Mute Sets.
static COMPILED_MUTE_SET_INDEX: LazyLock<RwLock<CompiledHiddenWordIndex>> =
    LazyLock::new(|| RwLock::new(CompiledHiddenWordIndex::default()));

/// Clear all account-scoped list caches & reactive stores on logout / account switch.
pub fn clear_lists_state() {
    LIST_EDIT_LOCKS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    LAST_SIGNED_CREATED_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    PRIVATE_TAG_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    STEALTH_PAYLOAD_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    *COMPILED_MUTE_SET_INDEX
        .write()
        .unwrap_or_else(|e| e.into_inner()) = CompiledHiddenWordIndex::default();

    if dioxus::core::Runtime::try_current().is_some() {
        USER_LISTS_STORE.resolve().clear_entries();
        *SUBSCRIBED_MUTE_SETS.write() = Vec::new();
        *SUBSCRIBED_MUTE_SET_COORDS.write() = Vec::new();
        LISTS_VERSION.with_mut(|v| *v = v.wrapping_add(1));
        MUTE_SET_INDEX_VERSION.with_mut(|v| *v = v.wrapping_add(1));
    }
}

/// Acquire the per-list async lock for `(kind, d_tag)`.
fn lock_for_list(key: &str) -> Arc<AsyncMutex<()>> {
    let mut map = LIST_EDIT_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
    map.entry(key.to_string())
        .or_insert_with(|| Arc::new(AsyncMutex::new(())))
        .clone()
}

/// Ensure the next signed replaceable/addressable event has `created_at > max(last_signed, remote_ts)`.
async fn await_created_at_to_supersede(key: &str, remote_ts: u64) -> Timestamp {
    let last_signed = LAST_SIGNED_CREATED_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)
        .copied()
        .unwrap_or(0);
    let floor = last_signed.max(remote_ts);
    let mut now = now_secs();
    if now <= floor {
        let wait_secs = (floor - now + 1).min(2);
        sleep_ms((wait_secs * 1000) as u32).await;
        now = now_secs().max(floor + 1);
    }
    LAST_SIGNED_CREATED_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key.to_string(), now);
    Timestamp::from(now)
}

/// Build the canonical `USER_LISTS_STORE` key.
pub fn list_store_key(kind: u16, d_tag: &str) -> String {
    format!("{kind}:{d_tag}")
}

/// Resolve target relays for private or stealth list events:
/// - If `kind 10013` Private Outbox relays (`OUTBOX_RELAYS`) are configured, route STRICTLY to them.
/// - Otherwise route to personal WRITE relays explicitly excluding `10088` `BROADCAST_RELAYS`.
async fn resolve_private_list_relays() -> Vec<String> {
    let outbox = relay::nip65::OUTBOX_RELAYS.peek().clone();
    let broadcast: HashSet<String> = relay::nip65::BROADCAST_RELAYS
        .peek()
        .iter()
        .map(|u| u.trim().trim_end_matches('/').to_ascii_lowercase())
        .collect();
    if !outbox.is_empty() {
        return outbox;
    }
    if let Some(client) = nostr_client::get_client() {
        let write_relays = client
            .relays()
            .with_capabilities(nostr_sdk::relay::RelayCapabilities::WRITE)
            .await;
        let filtered: Vec<String> = write_relays
            .keys()
            .map(|u| u.as_str().trim().trim_end_matches('/').to_string())
            .filter(|u| !broadcast.contains(&u.to_ascii_lowercase()))
            .collect();
        if !filtered.is_empty() {
            return filtered;
        }
    }
    Vec::new()
}

/// Publish a list event, enforcing fail-closed Private Outbox (`10013`) isolation
/// whenever `is_private_or_stealth` is true (never falling back to public broadcast
/// when no private/outbox relays can be resolved).
async fn publish_list_builder(
    builder: EventBuilder,
    event_type: QueueEventType,
    is_private_or_stealth: bool,
) -> Result<Event, String> {
    if is_private_or_stealth {
        let targets = resolve_private_list_relays().await;
        if targets.is_empty() {
            return Err(
                "No private outbox relays available; refusing to broadcast private/stealth list publicly."
                    .to_string(),
            );
        }
        return publish_queue::enqueue_builder_targeted(builder, event_type, targets).await;
    }
    publish_queue::enqueue_builder(builder, event_type).await
}

/// Fetch list events from BOTH the regular DB/READ pool AND any configured
/// `kind:10013` Private Outbox (`OUTBOX_RELAYS`) so private/stealth lists
/// written strictly to `OUTBOX_RELAYS` are symmetrically readable on every device.
async fn fetch_events_including_outbox(
    filter: Filter,
    timeout: Duration,
) -> Result<Vec<Event>, String> {
    let mut by_id: HashMap<EventId, Event> = HashMap::new();
    let pool_res = nostr_client::fetch_events_db_merge(filter.clone(), timeout).await;
    if let Ok(pool_events) = &pool_res {
        for ev in pool_events {
            by_id.insert(ev.id, ev.clone());
        }
    }
    let outbox = relay::nip65::OUTBOX_RELAYS.peek().clone();
    let mut outbox_ok = false;
    if !outbox.is_empty()
        && let Some(client) = nostr_client::get_client()
    {
        let connected: Vec<String> =
            relay::coverage::ensure_gossip_relays_connected(&client, &outbox)
                .await
                .into_iter()
                .map(|u| u.to_string())
                .collect();
        if !connected.is_empty()
            && let Ok(outbox_events) =
                relay::connection::fetch_events_from_relays(&client, filter, connected, timeout)
                    .await
        {
            outbox_ok = true;
            for ev in outbox_events {
                by_id.insert(ev.id, ev);
            }
        }
    }
    if pool_res.is_err() && !outbox_ok {
        return pool_res;
    }
    Ok(by_id.into_values().collect())
}

/// Spec-compliant NIP-09 deletion for any list event (emits `a`, `e`, and `k` tags).
pub async fn delete_list_event(event: &Event) -> Result<(), String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in to delete lists".to_string());
    }
    let kind_u16 = event.kind.as_u16();
    let mut tags = vec![
        Tag::event(event.id),
        Tag::custom("k", vec![kind_u16.to_string()]),
    ];
    let d_tag = event
        .tags
        .iter()
        .find(|t| t.kind() == "d")
        .and_then(|t| t.content())
        .map(str::to_string)
        .unwrap_or_default();
    if is_reserved_close_friends_list(kind_u16, &d_tag) {
        return Err(
            "Close Friends is managed exclusively from the Close Friends manager and cannot be deleted here."
                .to_string(),
        );
    }
    if is_addressable_list_kind(kind_u16) && !d_tag.is_empty() {
        let coord = Coordinate::new(event.kind, event.pubkey).identifier(&d_tag);
        tags.push(Tag::from(Nip01Tag::Coordinate {
            coordinate: coord,
            relay_hint: None,
        }));
    }
    let builder = EventBuilder::new(Kind::EventDeletion, "Deleted list").tags(tags);
    let is_private = kind_u16 == KIND_STEALTH_PRIVATE_LIST || !event.content.is_empty();
    publish_list_builder(builder, QueueEventType::Bookmark, is_private).await?;

    let key = list_store_key(kind_u16, &d_tag);
    if dioxus::core::Runtime::try_current().is_some() {
        USER_LISTS_STORE.resolve().remove_entry(&key);
        LISTS_VERSION.with_mut(|v| *v = v.wrapping_add(1));
    }
    Ok(())
}

/// Parse a single Nostr event (NIP-51 list/set, `30029` Mute Set, or NBIP-04 Stealth `30078`)
/// using the write-through decrypt cache when available.
pub async fn parse_list_event(event: &Event, decrypt_private: bool) -> Option<ParsedList> {
    let kind_u16 = event.kind.as_u16();
    let d_tag = event
        .tags
        .iter()
        .find(|t| t.kind() == "d")
        .and_then(|t| t.content())
        .map(str::to_string)
        .unwrap_or_default();
    let pubkey = event.pubkey.to_hex();
    let event_id = event.id.to_hex();
    let key = list_store_key(kind_u16, &d_tag);

    // ── NBIP-04 Stealth Private List (`kind 30078`) ───────────────────────
    if kind_u16 == KIND_STEALTH_PRIVATE_LIST {
        if !is_stealth_list_d_tag(&d_tag) {
            return None;
        }
        let cached = STEALTH_PAYLOAD_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&event_id)
            .cloned();
        let (payload_opt, decrypt_state) = if let Some(p) = cached {
            (Some(p), DecryptState::Decrypted)
        } else if !decrypt_private || !*nostr_client::HAS_SIGNER.peek() {
            (None, DecryptState::Locked)
        } else {
            match decrypt_stealth_content(event).await {
                Ok(p) => {
                    STEALTH_PAYLOAD_CACHE
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .put(event_id.clone(), p.clone());
                    (Some(p), DecryptState::Decrypted)
                }
                Err(err) => (None, DecryptState::Failed(err)),
            }
        };
        let (logical_kind, title, description, image, private_tags, read_only) =
            if let Some(p) = payload_opt {
                let ro = p.is_read_only_future_schema();
                (
                    p.list_kind,
                    p.title,
                    p.description,
                    p.image,
                    p.tags,
                    ro,
                )
            } else {
                (
                    30000,
                    "Encrypted Private List".to_string(),
                    "Unlock with your signer to view title and items".to_string(),
                    None,
                    Vec::new(),
                    true,
                )
            };
        return Some(ParsedList {
            key,
            kind: kind_u16,
            logical_kind,
            d_tag,
            event_id,
            pubkey,
            title,
            description,
            image,
            public_tags: Vec::new(),
            private_tags,
            is_stealth: true,
            read_only,
            decrypt_state,
            created_at: event.created_at.as_secs(),
            raw_event: event.clone(),
        });
    }

    // ── Standard NIP-51 list / set / `30029` Mute Set ─────────────────────
    if is_addressable_list_kind(kind_u16) && d_tag.is_empty() {
        return None;
    }
    let mut title = None;
    let mut description = String::new();
    let mut image = None;
    let mut public_tags = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let Some(name) = slice.first().map(String::as_str) else {
            continue;
        };
        let val = slice.get(1).map(String::as_str).unwrap_or("");
        match name {
            "d" | "alt" | "client" => {}
            "title" | "name" if title.is_none() && !val.trim().is_empty() => {
                title = Some(val.trim().to_string());
            }
            "description" if description.is_empty() && !val.trim().is_empty() => {
                description = val.trim().to_string();
            }
            "image" if image.is_none() && !val.trim().is_empty() => {
                image = Some(val.trim().to_string());
            }
            _ => public_tags.push(slice.to_vec()),
        }
    }
    let default_title = list_kind_spec(kind_u16)
        .map(|s| s.name.to_string())
        .unwrap_or_else(|| {
            if !d_tag.is_empty() {
                d_tag.clone()
            } else {
                format!("List ({kind_u16})")
            }
        });
    let title = title.unwrap_or_else(|| {
        if !d_tag.is_empty() && !is_singleton_list_kind(kind_u16) {
            d_tag.clone()
        } else {
            default_title
        }
    });

    let (private_tags, decrypt_state) = if event.content.trim().is_empty() {
        (Vec::new(), DecryptState::Plaintext)
    } else if let Some(cached) = PRIVATE_TAG_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&event_id)
        .cloned()
    {
        (cached, DecryptState::Decrypted)
    } else if !decrypt_private || !*nostr_client::HAS_SIGNER.peek() {
        (Vec::new(), DecryptState::Locked)
    } else {
        match decrypt_private_tags(event).await {
            Ok(tags) => {
                let arrays: Vec<Vec<String>> =
                    tags.into_iter().map(|t| t.as_slice().to_vec()).collect();
                PRIVATE_TAG_CACHE
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .put(event_id.clone(), arrays.clone());
                (arrays, DecryptState::Decrypted)
            }
            Err(err) => (Vec::new(), DecryptState::Failed(err)),
        }
    };

    Some(ParsedList {
        key,
        kind: kind_u16,
        logical_kind: kind_u16,
        d_tag,
        event_id,
        pubkey,
        title,
        description,
        image,
        public_tags,
        private_tags,
        is_stealth: false,
        read_only: matches!(decrypt_state, DecryptState::Locked | DecryptState::Failed(_)),
        decrypt_state,
        created_at: event.created_at.as_secs(),
        raw_event: event.clone(),
    })
}

async fn decrypt_stealth_content(event: &Event) -> Result<StealthPrivateListPayload, String> {
    let our_pubkey = nostr_client::get_cached_pubkey()?;
    if event.pubkey != our_pubkey {
        return Err("Cannot decrypt another account's stealth list".to_string());
    }
    let signer = crate::stores::signer::get_signer()
        .ok_or("Signer not initialized")?
        .as_nostr_signer();
    let json = signer
        .nip44_decrypt(&event.pubkey, &event.content)
        .await
        .map_err(|e| format!("Failed to decrypt stealth list: {e}"))?;
    parse_stealth_payload(&json)
}

/// Fetch all NIP-51 lists, singletons, `30029` Mute Sets, and NBIP-04 Stealth `30078` lists
/// for the signed-in user, hydrating `USER_LISTS_STORE`.
pub async fn fetch_all_user_lists() -> Result<Vec<ParsedList>, String> {
    let pubkey_hex = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let pubkey = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    relay::wait_for_user_relays(Duration::from_secs(5), "fetch_all_user_lists").await;

    let mut kinds: Vec<Kind> = CONTROL_CENTER_LIST_KINDS
        .iter()
        .map(|&k| Kind::from(k))
        .collect();
    kinds.push(Kind::Custom(KIND_STEALTH_PRIVATE_LIST));

    let filter = Filter::new().author(pubkey).kinds(kinds).limit(300);
    let events = fetch_events_including_outbox(filter, Duration::from_secs(10)).await?;

    // Deduplicate by `(kind, d_tag)` keeping newest `(created_at, Reverse(id))`.
    let mut newest: HashMap<(u16, String), Event> = HashMap::new();
    for ev in events {
        let kind_u16 = ev.kind.as_u16();
        let d_tag = ev
            .tags
            .iter()
            .find(|t| t.kind() == "d")
            .and_then(|t| t.content())
            .map(str::to_string)
            .unwrap_or_default();
        if kind_u16 == KIND_STEALTH_PRIVATE_LIST && !is_stealth_list_d_tag(&d_tag) {
            continue;
        }
        // Keep the encrypted Close Friends follow set isolated from generic NIP-51 Lists UI.
        if is_reserved_close_friends_list(kind_u16, &d_tag) {
            continue;
        }
        newest
            .entry((kind_u16, d_tag))
            .and_modify(|cur| {
                if (ev.created_at, std::cmp::Reverse(ev.id))
                    > (cur.created_at, std::cmp::Reverse(cur.id))
                {
                    *cur = ev.clone();
                }
            })
            .or_insert(ev);
    }

    let can_decrypt = *nostr_client::HAS_SIGNER.peek();
    let mut parsed = Vec::with_capacity(newest.len());
    for ev in newest.into_values() {
        if let Some(list) = parse_list_event(&ev, can_decrypt).await {
            if dioxus::core::Runtime::try_current().is_some() {
                USER_LISTS_STORE
                    .resolve()
                    .insert_entry(list.key.clone(), list.clone());
            }
            parsed.push(list);
        }
    }
    parsed.sort_compact_by_key(|l| std::cmp::Reverse(l.created_at));
    if dioxus::core::Runtime::try_current().is_some() {
        LISTS_VERSION.with_mut(|v| *v = v.wrapping_add(1));
    }

    // Refresh subscribed 30029 mute sets in parallel if kind 10026 was loaded.
    let _ = refresh_subscribed_mute_sets_from_store(&parsed).await;
    Ok(parsed)
}

/// Snapshot all lists currently cached in `USER_LISTS_STORE`, sorted newest first.
pub fn snapshot_user_lists() -> Vec<ParsedList> {
    if dioxus::core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    let _ver = *LISTS_VERSION.read();
    let mut items: Vec<ParsedList> = USER_LISTS_STORE
        .resolve()
        .snapshot_entries()
        .into_values()
        .collect();
    items.sort_compact_by_key(|l| std::cmp::Reverse(l.created_at));
    items
}

/// Resolve a `Route::ListDetail { identifier }` collision-free across:
/// 1. `private:<uuid>` -> NBIP-04 Stealth `30078`
/// 2. `naddr1...` -> NIP-19 coordinate
/// 3. `<kind>:<d_tag>` -> explicit kind+identifier
/// 4. Legacy bare `<d_tag>` fallback
pub async fn resolve_list_by_identifier(identifier: &str) -> Result<Option<ParsedList>, String> {
    let trimmed = identifier.trim();
    if let Some(uuid) = trimmed.strip_prefix("private:") {
        let key = list_store_key(KIND_STEALTH_PRIVATE_LIST, &stealth_d_tag(uuid));
        if let Some(cached) = USER_LISTS_STORE.resolve().peek_entry(&key) {
            return Ok(Some(cached));
        }
        let all = fetch_all_user_lists().await?;
        return Ok(all.into_iter().find(|l| l.key == key));
    }
    if trimmed.starts_with("naddr1")
        && let Ok(coord) = Coordinate::from_bech32(trimmed)
    {
        let key = list_store_key(coord.kind.as_u16(), &coord.identifier);
        if let Some(cached) = USER_LISTS_STORE.resolve().peek_entry(&key)
            && cached.pubkey.eq_ignore_ascii_case(&coord.public_key.to_hex())
        {
            return Ok(Some(cached));
        }
        let mut extra_relays = Vec::new();
        if crate::stores::auth_store::get_pubkey()
            .as_deref()
            .is_some_and(|me| me.eq_ignore_ascii_case(&coord.public_key.to_hex()))
        {
            extra_relays = relay::nip65::OUTBOX_RELAYS.peek().clone();
        }
        if let Some(ev) = nostr_client::fetch_event_by_coordinate_with_relays(
            coord.kind.as_u16(),
            coord.public_key.to_hex(),
            coord.identifier.clone(),
            extra_relays,
        )
        .await?
        {
            let can_decrypt = *nostr_client::HAS_SIGNER.peek();
            return Ok(parse_list_event(&ev, can_decrypt).await);
        }
        return Ok(None);
    }
    if let Some((kind_str, d_part)) = trimmed.split_once(':')
        && let Ok(kind_u16) = kind_str.parse::<u16>()
    {
        let key = list_store_key(kind_u16, d_part);
        if let Some(cached) = USER_LISTS_STORE.resolve().peek_entry(&key) {
            return Ok(Some(cached));
        }
        let all = fetch_all_user_lists().await?;
        return Ok(all.into_iter().find(|l| l.key == key));
    }
    // Legacy bare `d_tag` lookup
    let all = {
        let snap = snapshot_user_lists();
        if snap.is_empty() {
            fetch_all_user_lists().await?
        } else {
            snap
        }
    };
    Ok(all.into_iter().find(|l| l.d_tag == trimmed))
}

/// Create a new list in any of the 3 Option A Hybrid modes (`Public`, `InteroperablePrivate`, `StealthEncrypted`).
pub async fn create_list_hybrid(
    logical_kind: u16,
    title: String,
    description: String,
    privacy: ListPrivacyMode,
    initial_tags: Vec<Vec<String>>,
) -> Result<ParsedList, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in to create lists".to_string());
    }
    let pubkey_hex = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let pubkey = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let title = title.trim().to_string();
    if title.is_empty() {
        return Err("List name is required".to_string());
    }
    let uuid = crate::utils::generate_option_id();

    if privacy == ListPrivacyMode::StealthEncrypted {
        let d_tag = stealth_d_tag(&uuid);
        let key = list_store_key(KIND_STEALTH_PRIVATE_LIST, &d_tag);
        let lock = lock_for_list(&key);
        let _guard = lock.lock().await;
        let ts = await_created_at_to_supersede(&key, 0).await;

        let mut payload =
            StealthPrivateListPayload::new(logical_kind, title, description, ts.as_secs());
        payload.tags = initial_tags;
        let json = serialize_stealth_payload(&payload)?;
        let signer = crate::stores::signer::get_signer()
            .ok_or("Signer not initialized")?
            .as_nostr_signer();
        let ciphertext = signer
            .nip44_encrypt(&pubkey, &json)
            .await
            .map_err(|e| format!("Failed to encrypt stealth list: {e}"))?;

        let builder = EventBuilder::new(Kind::Custom(KIND_STEALTH_PRIVATE_LIST), ciphertext)
            .custom_created_at(ts)
            .tags([
                Tag::identifier(&d_tag),
                Tag::custom("alt", vec!["Encrypted private list".to_string()]),
            ]);
        let ev = publish_list_builder(builder, QueueEventType::Bookmark, true).await?;

        STEALTH_PAYLOAD_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(ev.id.to_hex(), payload);
        let parsed = parse_list_event(&ev, true)
            .await
            .ok_or("Failed to parse published stealth list")?;
        if dioxus::core::Runtime::try_current().is_some() {
            USER_LISTS_STORE
                .resolve()
                .insert_entry(parsed.key.clone(), parsed.clone());
            LISTS_VERSION.with_mut(|v| *v = v.wrapping_add(1));
        }
        return Ok(parsed);
    }

    // Standard public or interoperable private NIP-51 list
    if is_private_only_list_kind(logical_kind) && privacy == ListPrivacyMode::Public {
        return Err(
            "This list kind is private-only; items must be encrypted (NIP-44).".to_string(),
        );
    }
    if is_public_only_list_kind(logical_kind) && privacy == ListPrivacyMode::InteroperablePrivate {
        return Err("This list kind is public-only; private items are not allowed.".to_string());
    }
    let d_tag = if is_singleton_list_kind(logical_kind) {
        String::new()
    } else if privacy == ListPrivacyMode::InteroperablePrivate {
        uuid
    } else {
        let slug = crate::utils::slugify(&title);
        if slug.is_empty() || (logical_kind == NAMED_PEOPLE && slug == CLOSE_FRIENDS_D_TAG) {
            uuid
        } else {
            slug
        }
    };
    let key = list_store_key(logical_kind, &d_tag);
    let lock = lock_for_list(&key);
    let _guard = lock.lock().await;
    let ts = await_created_at_to_supersede(&key, 0).await;

    let mut public_tag_objs: Vec<Tag> = Vec::new();
    if !d_tag.is_empty() {
        public_tag_objs.push(Tag::identifier(&d_tag));
    }
    public_tag_objs.push(Tag::custom("title", vec![title.clone()]));
    if !description.trim().is_empty() {
        public_tag_objs.push(Tag::custom(
            "description",
            vec![description.trim().to_string()],
        ));
    }
    if let Some(spec) = list_kind_spec(logical_kind) {
        public_tag_objs.push(Tag::custom("alt", vec![spec.name.to_string()]));
    }

    let is_private = privacy == ListPrivacyMode::InteroperablePrivate;
    let content = if is_private {
        let parsed_priv: Vec<Tag> = initial_tags
            .iter()
            .filter_map(|arr| Tag::parse(arr.clone()).ok())
            .collect();
        // Encrypt `"[]"` even when empty so newly created InteroperablePrivate lists
        // keep `has_private_items() == true` and never publish the first added item publicly.
        encrypt_private_tags_for_pubkey_including_empty(&parsed_priv, pubkey).await?
    } else {
        for arr in &initial_tags {
            if let Ok(t) = Tag::parse(arr.clone()) {
                public_tag_objs.push(t);
            }
        }
        String::new()
    };

    let builder = EventBuilder::new(Kind::from(logical_kind), content)
        .custom_created_at(ts)
        .tags(public_tag_objs);
    let ev = publish_list_builder(builder, QueueEventType::Bookmark, is_private).await?;

    if is_private {
        PRIVATE_TAG_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(ev.id.to_hex(), initial_tags);
    }
    let parsed = parse_list_event(&ev, true)
        .await
        .ok_or("Failed to parse published list")?;
    if dioxus::core::Runtime::try_current().is_some() {
        USER_LISTS_STORE
            .resolve()
            .insert_entry(parsed.key.clone(), parsed.clone());
        LISTS_VERSION.with_mut(|v| *v = v.wrapping_add(1));
    }
    Ok(parsed)
}

/// Edit a list atomically under `ListEditLocks` (fail-closed if undecrypted or future schema).
/// Mutator receives `(&mut public_tags, &mut private_tags)`.
pub async fn mutate_list_tags<F>(list: &ParsedList, mutate: F) -> Result<ParsedList, String>
where
    F: FnOnce(&mut Vec<Vec<String>>, &mut Vec<Vec<String>>),
{
    let session_gen = crate::stores::auth_store::session_generation();
    let pubkey_hex = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let pubkey = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;

    let lock = lock_for_list(&list.key);
    let _guard = lock.lock().await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed while waiting to edit list".to_string());
    }
    let mut current = USER_LISTS_STORE
        .resolve()
        .peek_entry(&list.key)
        .unwrap_or_else(|| list.clone());
    // Remote-base verification: probe DB + relays (including 10013 Private Outbox)
    // for a newer version of this list before mutating so changes from other
    // devices are never silently overwritten.
    {
        let query_kind = if current.is_stealth {
            Kind::Custom(KIND_STEALTH_PRIVATE_LIST)
        } else {
            Kind::from(current.kind)
        };
        let mut base_filter = Filter::new().author(pubkey).kind(query_kind).limit(1);
        if !current.d_tag.is_empty() {
            base_filter = base_filter.identifier(&current.d_tag);
        }
        if let Ok(remote_events) =
            fetch_events_including_outbox(base_filter, Duration::from_secs(4)).await
            && let Some(newest_remote) = remote_events
                .into_iter()
                .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
            && newest_remote.created_at.as_secs() > current.created_at
            && let Some(fresh_parsed) = parse_list_event(&newest_remote, true).await
        {
            current = fresh_parsed;
        }
    }
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed while verifying list base".to_string());
    }
    if !current.pubkey.eq_ignore_ascii_case(&pubkey_hex) {
        return Err("Cannot modify a list owned by another account.".to_string());
    }
    if current.is_close_friends() {
        return Err(
            "Close Friends is encrypted and must be edited via the Close Friends manager."
                .to_string(),
        );
    }
    if current.read_only {
        return Err(
            "This list is locked or from a newer schema version and cannot be modified."
                .to_string(),
        );
    }
    if matches!(
        current.decrypt_state,
        DecryptState::Locked | DecryptState::Failed(_)
    ) {
        return Err("Cannot edit list while encrypted items are locked.".to_string());
    }
    let ts = await_created_at_to_supersede(&current.key, current.created_at).await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed while preparing list update".to_string());
    }

    let mut public_tags = current.public_tags.clone();
    let mut private_tags = current.private_tags.clone();
    mutate(&mut public_tags, &mut private_tags);

    if current.is_private_only()
        && public_tags
            .iter()
            .any(|tag| !current.public_tags.contains(tag))
    {
        return Err("This list kind is private-only; public items are not allowed.".to_string());
    }
    if current.is_public_only()
        && private_tags
            .iter()
            .any(|tag| !current.private_tags.contains(tag))
    {
        return Err(
            "This list kind is public-only; encrypted private items are not allowed.".to_string(),
        );
    }

    if current.is_stealth {
        let cached_payload = STEALTH_PAYLOAD_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&current.event_id)
            .cloned();
        // On LRU cache miss, re-decrypt `current.raw_event` fail-closed instead
        // of synthesizing an empty payload that would wipe extra metadata.
        let mut payload = match cached_payload {
            Some(p) => p,
            None => decrypt_stealth_content(&current.raw_event).await?,
        };
        if !crate::stores::auth_store::session_current(session_gen) {
            return Err("Account session changed while decrypting stealth list".to_string());
        }
        payload.tags = private_tags.clone();
        payload.updated_at = ts.as_secs();
        let json = serialize_stealth_payload(&payload)?;
        let signer = crate::stores::signer::get_signer()
            .ok_or("Signer not initialized")?
            .as_nostr_signer();
        let signer_pk = signer
            .get_public_key()
            .await
            .map_err(|e| format!("Failed to verify signer public key: {e}"))?;
        if signer_pk != pubkey || !crate::stores::auth_store::session_current(session_gen) {
            return Err("Active signer changed; aborting stealth list update".to_string());
        }
        let ciphertext = signer
            .nip44_encrypt(&pubkey, &json)
            .await
            .map_err(|e| format!("Failed to encrypt stealth list: {e}"))?;
        let builder = EventBuilder::new(Kind::Custom(KIND_STEALTH_PRIVATE_LIST), ciphertext)
            .custom_created_at(ts)
            .tags([
                Tag::identifier(&current.d_tag),
                Tag::custom("alt", vec!["Encrypted private list".to_string()]),
            ]);
        let ev = publish_list_builder(builder, QueueEventType::Bookmark, true).await?;
        if !crate::stores::auth_store::session_current(session_gen) {
            return Err("Account session changed after publishing stealth list".to_string());
        }
        STEALTH_PAYLOAD_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(ev.id.to_hex(), payload);
        let updated = parse_list_event(&ev, true)
            .await
            .ok_or("Failed to parse updated stealth list")?;
        if crate::stores::auth_store::session_current(session_gen)
            && dioxus::core::Runtime::try_current().is_some()
        {
            USER_LISTS_STORE
                .resolve()
                .insert_entry(updated.key.clone(), updated.clone());
            LISTS_VERSION.with_mut(|v| *v = v.wrapping_add(1));
        }
        return Ok(updated);
    }

    // Standard NIP-51 list/set update (preserving unknown public metadata tags
    // such as `alt` and `client` verbatim from `current.raw_event`).
    let mut tag_objs = Vec::new();
    if !current.d_tag.is_empty() {
        tag_objs.push(Tag::identifier(&current.d_tag));
    }
    if !current.title.is_empty() && !is_singleton_list_kind(current.kind) {
        tag_objs.push(Tag::custom("title", vec![current.title.clone()]));
    }
    if !current.description.is_empty() {
        tag_objs.push(Tag::custom("description", vec![current.description.clone()]));
    }
    if let Some(ref img) = current.image {
        tag_objs.push(Tag::custom("image", vec![img.clone()]));
    }
    for orig_tag in current.raw_event.tags.iter() {
        if matches!(orig_tag.kind(), "alt" | "client") {
            tag_objs.push(orig_tag.clone());
        }
    }
    for arr in &public_tags {
        if let Ok(t) = Tag::parse(arr.clone()) {
            tag_objs.push(t);
        }
    }
    let keep_private_mode = if current.is_private_only() {
        true
    } else if current.is_public_only() {
        !private_tags.is_empty()
    } else {
        current.has_private_items() || !private_tags.is_empty()
    };
    let content = if keep_private_mode {
        let priv_objs: Vec<Tag> = private_tags
            .iter()
            .filter_map(|arr| Tag::parse(arr.clone()).ok())
            .collect();
        encrypt_private_tags_for_pubkey_including_empty(&priv_objs, pubkey).await?
    } else {
        String::new()
    };
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed while encrypting list update".to_string());
    }
    let builder = EventBuilder::new(Kind::from(current.kind), content)
        .custom_created_at(ts)
        .tags(tag_objs);
    let event_type = if current.kind == Kind::MuteList.as_u16() {
        QueueEventType::Mute
    } else {
        QueueEventType::Bookmark
    };
    // Resolve the 10000 / 10013 split-brain: kind-10000 mute lists publish to
    // the user's standard WRITE relays (matching `muting.rs`, which also reads
    // 10013 Private Outbox), while non-10000 private lists honor 10013 isolation.
    let route_private_only = keep_private_mode && current.kind != Kind::MuteList.as_u16();
    let ev = publish_list_builder(builder, event_type, route_private_only).await?;
    if current.kind == Kind::MuteList.as_u16() {
        nostr_client::invalidate_mute_block_cache();
    }
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed after publishing list update".to_string());
    }
    if keep_private_mode {
        PRIVATE_TAG_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(ev.id.to_hex(), private_tags);
    }
    let updated = parse_list_event(&ev, true)
        .await
        .ok_or("Failed to parse updated list")?;
    if crate::stores::auth_store::session_current(session_gen)
        && dioxus::core::Runtime::try_current().is_some()
    {
        USER_LISTS_STORE
            .resolve()
            .insert_entry(updated.key.clone(), updated.clone());
        LISTS_VERSION.with_mut(|v| *v = v.wrapping_add(1));
    }
    Ok(updated)
}

// ── Subscribable Mute Sets (`kind 30029` + `kind 10026`) ─────────────────

/// Publish or update a shareable public Mute Set (`kind 30029`), preserving unknown tags.
pub async fn publish_mute_set(
    d_tag: Option<String>,
    title: String,
    description: Option<String>,
    words: Vec<String>,
    extra_tags: Vec<Vec<String>>,
) -> Result<MuteSetRecord, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in to publish a Mute Set".to_string());
    }
    let title = title.trim().to_string();
    if title.is_empty() {
        return Err("Mute Set title is required".to_string());
    }
    let d_tag = d_tag
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            let slug = crate::utils::slugify(&title);
            if slug.is_empty() {
                crate::utils::generate_option_id()
            } else {
                slug
            }
        });
    let key = list_store_key(KIND_MUTE_SET, &d_tag);
    let lock = lock_for_list(&key);
    let _guard = lock.lock().await;
    let ts = await_created_at_to_supersede(&key, 0).await;

    let mut tags = vec![
        Tag::identifier(&d_tag),
        Tag::custom("title", vec![title]),
        Tag::custom("alt", vec!["Shareable hidden words mute set".to_string()]),
    ];
    if let Some(desc) = description.filter(|s| !s.trim().is_empty()) {
        tags.push(Tag::custom("description", vec![desc.trim().to_string()]));
    }
    let mut seen = HashSet::new();
    for raw in words {
        if seen.len() >= MAX_WORDS_PER_SET {
            break;
        }
        if let Some(norm) = normalize_muted_word(&raw)
            && seen.insert(norm.clone())
        {
            tags.push(Tag::custom("word", vec![norm]));
        }
    }
    // Preserve unrecognized `p`/`t`/`e` tags untouched.
    for arr in extra_tags {
        if let Ok(t) = Tag::parse(arr) {
            tags.push(t);
        }
    }
    let builder = EventBuilder::new(Kind::Custom(KIND_MUTE_SET), "")
        .custom_created_at(ts)
        .tags(tags);
    let ev = publish_queue::enqueue_builder(builder, QueueEventType::Mute).await?;
    let record = parse_mute_set_event(&ev).ok_or("Failed to parse published Mute Set")?;
    if let Some(parsed) = parse_list_event(&ev, true).await
        && dioxus::core::Runtime::try_current().is_some()
    {
        USER_LISTS_STORE
            .resolve()
            .insert_entry(parsed.key.clone(), parsed);
        LISTS_VERSION.with_mut(|v| *v = v.wrapping_add(1));
    }
    Ok(record)
}

/// Subscribe or unsubscribe to a `30029:<pk>:<d>` Mute Set inside encrypted `kind 10026`.
/// Fetches remote `kind:10026` (including `10013` Private Outbox) under the per-list
/// lock and applies a delta merge so multi-device subscriptions are never clobbered.
pub async fn set_mute_set_subscription(coord_or_naddr: &str, subscribe: bool) -> Result<Vec<String>, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in to subscribe to Mute Sets".to_string());
    }
    let session_gen = crate::stores::auth_store::session_generation();
    let canon = nostrblue_protocol::pinboards::canonicalize_coordinate(coord_or_naddr)
        .filter(|c| c.starts_with("30029:"))
        .ok_or("Enter a valid 30029 Mute Set naddr or coordinate")?;
    let pubkey_hex = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let pubkey = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;

    let key = list_store_key(KIND_SUBSCRIBED_MUTE_SETS, "");
    let lock = lock_for_list(&key);
    let _guard = lock.lock().await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }

    // Fetch latest remote kind-10026 (including Private Outbox) before applying
    // the delta so subscriptions edited on another device are never overwritten.
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::Custom(KIND_SUBSCRIBED_MUTE_SETS))
        .limit(10);
    let remote_events = fetch_events_including_outbox(filter, Duration::from_secs(8))
        .await
        .map_err(|e| format!("Failed to load remote mute-set subscriptions before update: {e}"))?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let newest_remote = remote_events
        .into_iter()
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)));
    let (mut coords, remote_ts) = if let Some(ev) = newest_remote {
        let parsed = parse_list_event(&ev, true)
            .await
            .ok_or("Failed to parse remote mute-set subscription list")?;
        if matches!(
            parsed.decrypt_state,
            DecryptState::Locked | DecryptState::Failed(_)
        ) {
            return Err(
                "Cannot update mute-set subscriptions while encrypted remote list is unreadable."
                    .to_string(),
            );
        }
        (
            parse_subscribed_mute_set_coords(&parsed.private_tags),
            ev.created_at.as_secs(),
        )
    } else {
        (SUBSCRIBED_MUTE_SET_COORDS.peek().clone(), 0)
    };

    if subscribe {
        if !coords.contains(&canon) {
            coords.push(canon);
        }
    } else {
        coords.retain(|c| c != &canon);
    }

    let priv_tags: Vec<Tag> = coords
        .iter()
        .filter_map(|c| Tag::parse(vec!["a".to_string(), c.clone()]).ok())
        .collect();
    let encrypted = encrypt_private_tags_for_pubkey_including_empty(&priv_tags, pubkey).await?;
    let ts = await_created_at_to_supersede(&key, remote_ts).await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let builder = EventBuilder::new(Kind::Custom(KIND_SUBSCRIBED_MUTE_SETS), encrypted)
        .custom_created_at(ts)
        .tag(Tag::custom("alt", vec!["Encrypted subscribed mute sets".to_string()]));
    let ev = publish_list_builder(builder, QueueEventType::Mute, true).await?;

    let raw_arrays: Vec<Vec<String>> = coords
        .iter()
        .map(|c| vec!["a".to_string(), c.clone()])
        .collect();
    PRIVATE_TAG_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(ev.id.to_hex(), raw_arrays);

    hydrate_subscribed_mute_sets_by_coords(coords.clone()).await?;
    Ok(coords)
}

/// Authenticated bootstrap loader: fetches the active user's encrypted `kind 10026`
/// (including `10013` Private Outbox) and hydrates subscribed `kind 30029` Mute Sets
/// into `COMPILED_MUTE_SET_INDEX` so hidden-word filters work immediately after login.
pub async fn hydrate_subscribed_mute_sets_for_active_user() -> Result<(), String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Ok(());
    }
    let session_gen = crate::stores::auth_store::session_generation();
    let Some(pubkey_hex) = crate::stores::auth_store::get_pubkey() else {
        return Ok(());
    };
    let pubkey = PublicKey::parse(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let filter = Filter::new()
        .author(pubkey)
        .kind(Kind::Custom(KIND_SUBSCRIBED_MUTE_SETS))
        .limit(10);
    let events = fetch_events_including_outbox(filter, Duration::from_secs(8)).await?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Ok(());
    }
    let Some(newest) = events
        .into_iter()
        .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
    else {
        return Ok(());
    };
    let Some(parsed) = parse_list_event(&newest, true).await else {
        return Ok(());
    };
    if !crate::stores::auth_store::session_current(session_gen) {
        return Ok(());
    }
    if matches!(
        parsed.decrypt_state,
        DecryptState::Locked | DecryptState::Failed(_)
    ) {
        return Ok(());
    }
    let coords = parse_subscribed_mute_set_coords(&parsed.private_tags);
    hydrate_subscribed_mute_sets_by_coords(coords).await
}

async fn refresh_subscribed_mute_sets_from_store(lists: &[ParsedList]) -> Result<(), String> {
    let sub_list = lists
        .iter()
        .find(|l| l.kind == KIND_SUBSCRIBED_MUTE_SETS);
    let Some(list) = sub_list else {
        return Ok(());
    };
    let coords = parse_subscribed_mute_set_coords(&list.private_tags);
    hydrate_subscribed_mute_sets_by_coords(coords).await
}

/// Fetch each subscribed `kind 30029` Mute Set in subscription order and recompile the O(N) Aho-Corasick index.
pub async fn hydrate_subscribed_mute_sets_by_coords(coords: Vec<String>) -> Result<(), String> {
    let mut fetched_sets = Vec::new();
    for coord_str in &coords {
        if let Ok(coord) = Coordinate::parse(coord_str)
            && let Ok(Some(ev)) = nostr_client::fetch_event_by_coordinate_with_relays(
                coord.kind.as_u16(),
                coord.public_key.to_hex(),
                coord.identifier,
                vec![],
            )
            .await
            && let Some(rec) = parse_mute_set_event(&ev)
        {
            fetched_sets.push(rec);
        }
    }
    let compiled = CompiledHiddenWordIndex::build(std::iter::empty::<&str>(), &fetched_sets);
    *COMPILED_MUTE_SET_INDEX
        .write()
        .unwrap_or_else(|e| e.into_inner()) = compiled;
    if dioxus::core::Runtime::try_current().is_some() {
        *SUBSCRIBED_MUTE_SET_COORDS.write() = coords;
        *SUBSCRIBED_MUTE_SETS.write() = fetched_sets;
        MUTE_SET_INDEX_VERSION.with_mut(|v| *v = v.wrapping_add(1));
    }
    Ok(())
}

/// Fetch public `kind 30029` Mute Sets from relays for the Safety tab discovery catalog.
pub async fn fetch_discoverable_mute_sets(limit: usize) -> Result<Vec<MuteSetRecord>, String> {
    let filter = Filter::new().kind(Kind::Custom(KIND_MUTE_SET)).limit(limit);
    let events = nostr_client::fetch_events_db_merge(filter, Duration::from_secs(8)).await?;
    let mut by_coord: HashMap<String, MuteSetRecord> = HashMap::new();
    for ev in events {
        if let Some(rec) = parse_mute_set_event(&ev) {
            by_coord
                .entry(rec.a_tag.clone())
                .and_modify(|cur| {
                    if rec.created_at > cur.created_at {
                        *cur = rec.clone();
                    }
                })
                .or_insert(rec);
        }
    }
    let mut sets: Vec<MuteSetRecord> = by_coord.into_values().collect();
    sets.sort_compact_by_key(|s| std::cmp::Reverse(s.created_at));
    Ok(sets)
}

/// O(N) single-pass check against compiled subscribed `kind 30029` Mute Sets.
/// Safe to call from `content_policy.rs` and `use_content_filter.rs`.
pub fn match_subscribed_mute_word(text: &str, hashtags: &[String]) -> Option<HiddenWordMatch> {
    let guard = COMPILED_MUTE_SET_INDEX
        .read()
        .unwrap_or_else(|e| e.into_inner());
    guard.find_first_match(text, hashtags).cloned()
}

/// Detect deleted (`NIP-09`) or vanished (`NIP-62`) entries currently sitting inside a list.
pub fn detect_deleted_items(list: &ParsedList) -> Vec<DeletedListItem> {
    let mut deleted = Vec::new();
    let check_tag = |arr: &[String], is_private: bool, out: &mut Vec<DeletedListItem>| {
        let Some(kind) = arr.first().map(String::as_str) else {
            return;
        };
        let Some(val) = arr.get(1).map(String::as_str) else {
            return;
        };
        if kind == "p"
            && let Ok(pk) = PublicKey::parse(val)
            && crate::stores::event_cache::is_author_vanished_peek(&pk, now_secs())
        {
            out.push(DeletedListItem {
                tag_kind: "p".to_string(),
                value: val.to_string(),
                is_private,
                reason: "Account vanished (NIP-62)".to_string(),
            });
        } else if kind == "e"
            && let Ok(eid) = EventId::from_hex(val)
        {
            // Verify deletion against the target event's real author pubkey (from
            // `event_cache` or NIP-10/51 optional `e`-tag pubkey slot), never
            // assuming the list owner authored the saved event.
            let target_author = crate::stores::event_cache::peek_note(&eid)
                .map(|n| n.event.pubkey)
                .or_else(|| {
                    arr.get(4)
                        .or_else(|| arr.get(3))
                        .and_then(|s| PublicKey::from_hex(s).ok())
                });
            if let Some(author_pk) = target_author
                && crate::stores::event_cache::is_event_deleted_peek(&eid, &author_pk)
            {
                out.push(DeletedListItem {
                    tag_kind: "e".to_string(),
                    value: val.to_string(),
                    is_private,
                    reason: "Event deleted (NIP-09)".to_string(),
                });
            }
        }
    };
    for arr in &list.public_tags {
        check_tag(arr, false, &mut deleted);
    }
    for arr in &list.private_tags {
        check_tag(arr, true, &mut deleted);
    }
    deleted
}

/// Scan the signed-in user's contacts (`kind 3`) for accounts inactive longer than `quiet_days`
/// or vanished via NIP-62 (powers `/lists/quiet-follows`).
pub async fn scan_quiet_follows(quiet_days: u64) -> Result<Vec<QuietFollowCandidate>, String> {
    let pubkey_hex = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let contacts = nostr_client::fetch_contacts(pubkey_hex).await?;
    if contacts.is_empty() {
        return Ok(Vec::new());
    }
    let now = now_secs();
    let cutoff = now.saturating_sub(quiet_days.saturating_mul(86_400));
    let mut latest_by_author: HashMap<String, u64> = HashMap::new();

    // Phase 1: check local DB per-author (`limit(1)`) so active follows already
    // present locally are resolved without crowding shared relay limits.
    let mut unresolved: Vec<PublicKey> = Vec::new();
    let db = nostr_client::get_client().map(|c| c.database().clone());
    for pk_hex in &contacts {
        let Ok(pk) = PublicKey::parse(pk_hex) else {
            continue;
        };
        let mut found_in_db = false;
        if let Some(ref db) = db {
            let f = Filter::new()
                .author(pk)
                .kinds([Kind::TextNote, Kind::Repost, Kind::LongFormTextNote])
                .since(Timestamp::from(cutoff))
                .limit(1);
            if let Ok(events) = db.query(f).await
                && let Some(ev) = events.into_iter().max_by_key(|e| e.created_at)
            {
                latest_by_author.insert(pk.to_hex(), ev.created_at.as_secs());
                found_in_db = true;
            }
        }
        if !found_in_db {
            unresolved.push(pk);
        }
    }

    // Phase 2: query relays for remaining unconfirmed authors in small chunks of
    // 10 authors (eliminating 80-author `.limit(400)` crowding where prolific
    // accounts starve lower-volume active follows).
    for chunk in unresolved.chunks(10) {
        let filter = Filter::new()
            .authors(chunk.to_vec())
            .kinds([Kind::TextNote, Kind::Repost, Kind::LongFormTextNote])
            .since(Timestamp::from(cutoff))
            .limit(200);
        if let Ok(events) =
            nostr_client::fetch_events_db_merge(filter, Duration::from_secs(6)).await
        {
            for ev in events {
                let pk_hex = ev.pubkey.to_hex();
                let ts = ev.created_at.as_secs();
                latest_by_author
                    .entry(pk_hex)
                    .and_modify(|cur| {
                        if ts > *cur {
                            *cur = ts;
                        }
                    })
                    .or_insert(ts);
            }
        }
    }

    let mut candidates = Vec::new();
    for pk_hex in contacts {
        let is_vanished = PublicKey::parse(&pk_hex)
            .ok()
            .is_some_and(|pk| crate::stores::event_cache::is_author_vanished_peek(&pk, now));
        let last = latest_by_author.get(&pk_hex).copied();
        if is_vanished || last.is_none() {
            candidates.push(QuietFollowCandidate {
                pubkey: pk_hex,
                last_activity_at: last,
                is_vanished,
                days_quiet: last.map(|ts| now.saturating_sub(ts) / 86_400),
            });
        }
    }
    // Sort vanished accounts first, then quietest accounts.
    candidates.sort_compact_by_key(|c| (!c.is_vanished, c.last_activity_at.unwrap_or(0)));
    Ok(candidates)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct _BackupMarker {
    saved_at: u64,
}

#[cfg(test)]
mod privacy_invariant_tests {
    use super::*;

    #[test]
    fn reserved_close_friends_and_kind_privacy_invariants() {
        assert!(is_reserved_close_friends_list(NAMED_PEOPLE, CLOSE_FRIENDS_D_TAG));
        assert!(!is_reserved_close_friends_list(NAMED_PEOPLE, "work-team"));
        assert!(!is_reserved_close_friends_list(30003, CLOSE_FRIENDS_D_TAG));

        // Private-only NIP-51 kinds (10013 private relays, 10026 subscribed mute sets)
        assert!(is_private_only_list_kind(KIND_PRIVATE_OUTBOX));
        assert!(is_private_only_list_kind(KIND_SUBSCRIBED_MUTE_SETS));
        assert!(!is_public_only_list_kind(KIND_PRIVATE_OUTBOX));
        assert!(!is_public_only_list_kind(KIND_SUBSCRIBED_MUTE_SETS));

        // Public-only NIP-51 kinds (10001 pinned notes, 30029 mute sets)
        assert!(is_public_only_list_kind(KIND_PINNED_NOTES));
        assert!(is_public_only_list_kind(KIND_MUTE_SET));
        assert!(!is_private_only_list_kind(KIND_PINNED_NOTES));

        // Mixed-privacy kinds allow both public and private items
        assert!(!is_private_only_list_kind(NAMED_PEOPLE));
        assert!(!is_public_only_list_kind(NAMED_PEOPLE));
    }
}
