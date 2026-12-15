use crate::error::NostrBlueError;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client::PublishResult;
use crate::stores::{auth_store, nostr_client, relay};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use dioxus_stores::Store;
use instant::Instant;
use lru::LruCache;
use nostr::nips::nip17;
use nostr::prelude::{Event, EventId, Filter, Kind, PublicKey, Timestamp, UnsignedEvent};
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const MAX_DECRYPT_CACHE_SIZE: usize = 500;
const MAX_GIFT_WRAP_CACHE_SIZE: usize = 1000;

/// Cached decryption result for NIP-04 messages
enum DecryptResult {
    Success(String),
    RetryableFailure(Instant),
}

/// Cached unwrap result for NIP-59 kind-1059 gift wraps (shared between
/// NIP-17 DMs and Marmot kind-444 Welcomes so signers never re-decrypt).
enum GiftWrapCacheEntry {
    Unwrapped(nostr::nips::nip59::UnwrappedGift),
    RetryableFailure(Instant),
}

static DECRYPT_CACHE: OnceLock<Mutex<LruCache<(String, EventId), DecryptResult>>> = OnceLock::new();
static GIFT_WRAP_CACHE: OnceLock<Mutex<LruCache<(String, EventId), GiftWrapCacheEntry>>> =
    OnceLock::new();

fn get_decrypt_cache() -> &'static Mutex<LruCache<(String, EventId), DecryptResult>> {
    DECRYPT_CACHE.get_or_init(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(MAX_DECRYPT_CACHE_SIZE).unwrap(),
        ))
    })
}

fn get_gift_wrap_cache() -> &'static Mutex<LruCache<(String, EventId), GiftWrapCacheEntry>> {
    GIFT_WRAP_CACHE.get_or_init(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(MAX_GIFT_WRAP_CACHE_SIZE).unwrap(),
        ))
    })
}

fn active_cache_owner() -> String {
    auth_store::get_pubkey()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

const RETRY_COOLDOWN_SECS: u64 = 10;

/// Unwrap a NIP-59 kind-1059 gift wrap using the shared per-account bounded LRU cache.
///
/// Prevents NIP-07, NIP-46, and NIP-55 signers from being prompted repeatedly
/// for the same gift wrap across DM init, self-sent recovery, live streams,
/// and Marmot Welcome sync.
pub async fn unwrap_gift_wrap_cached(
    signer: &dyn crate::stores::signer::BlueSigner,
    wrap: &Event,
) -> Result<nostr::nips::nip59::UnwrappedGift, String> {
    let cache_key = (active_cache_owner(), wrap.id);
    {
        let mut cache = get_gift_wrap_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.get(&cache_key) {
            match cached {
                GiftWrapCacheEntry::Unwrapped(unwrapped) => return Ok(unwrapped.clone()),
                GiftWrapCacheEntry::RetryableFailure(failed_at) => {
                    if failed_at.elapsed().as_secs() < RETRY_COOLDOWN_SECS {
                        return Err("Gift wrap unwrap failed, retrying soon".to_string());
                    }
                }
            }
        }
    }

    match crate::stores::signer::unwrap_gift_wrap(signer, wrap).await {
        Ok(unwrapped) => {
            let mut cache = get_gift_wrap_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache.put(cache_key, GiftWrapCacheEntry::Unwrapped(unwrapped.clone()));
            Ok(unwrapped)
        }
        Err(e) => {
            let mut cache = get_gift_wrap_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache.put(cache_key, GiftWrapCacheEntry::RetryableFailure(Instant::now()));
            Err(e)
        }
    }
}

/// The newest kind-10050 (NIP-17) inbox list of `recipient_pk` found in
/// `events`, as relay URLs.
fn inbox_relays_from(
    events: impl IntoIterator<Item = Event>,
) -> Vec<nostr::types::url::RelayUrl> {
    let Some(newest) = events.into_iter().max_by_key(|event| event.created_at) else {
        return Vec::new();
    };
    nip17::extract_relay_list(&newest).collect()
}

/// How long a recipient's cached kind-10050 DM inbox relay list is considered
/// fresh before triggering a background refresh from relays/indexers.
const RECIPIENT_INBOX_REFRESH_TTL: Duration = Duration::from_secs(15 * 60);

static RECIPIENT_INBOX_REFRESHED: std::sync::LazyLock<
    std::sync::Mutex<HashMap<PublicKey, instant::Instant>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

fn recipient_inbox_needs_refresh(pk: &PublicKey) -> bool {
    let map = RECIPIENT_INBOX_REFRESHED
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    match map.get(pk) {
        Some(ts) => ts.elapsed() >= RECIPIENT_INBOX_REFRESH_TTL,
        None => true,
    }
}

fn mark_recipient_inbox_refreshed(pk: PublicKey) {
    let mut map = RECIPIENT_INBOX_REFRESHED
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if map.len() >= 1_024 {
        map.retain(|_, ts| ts.elapsed() < RECIPIENT_INBOX_REFRESH_TTL);
    }
    map.insert(pk, instant::Instant::now());
}

async fn fetch_recipient_inbox_relays_network(
    client: &nostr_sdk::client::Client,
    recipient_pk: PublicKey,
) -> Vec<nostr::types::url::RelayUrl> {
    let filter = Filter::new()
        .author(recipient_pk)
        .kind(Kind::InboxRelays)
        .limit(1);
    let relays = match nostr_client::fetch_with_client(
        client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Fast,
    )
    .await
    {
        Ok(events) if !events.is_empty() => {
            let relays = inbox_relays_from(events);
            if relays.is_empty() {
                recipient_inbox_relays_from_indexers(client, recipient_pk).await
            } else {
                relays
            }
        }
        _ => recipient_inbox_relays_from_indexers(client, recipient_pk).await,
    };
    mark_recipient_inbox_refreshed(recipient_pk);
    relays
}

/// The recipient's DM inbox relays (NIP-17 kind 10050), newest list first
/// from the local database (with a 15-minute TTL background refresh so updated
/// kind-10050 lists are picked up), then the general pool, then the indexers —
/// the only path that reaches DISCOVERY-only relays. Empty when the recipient
/// has published no inbox list: NIP-17 says such a user is not ready to
/// receive messages and clients must not try.
async fn recipient_inbox_relays(
    client: &nostr_sdk::client::Client,
    recipient_pk: PublicKey,
) -> Vec<nostr::types::url::RelayUrl> {
    let filter = Filter::new()
        .author(recipient_pk)
        .kind(Kind::InboxRelays)
        .limit(1);

    let cached_events = client
        .database()
        .query(filter)
        .await
        .unwrap_or_default();
    let cached = inbox_relays_from(cached_events);
    if !cached.is_empty() {
        if recipient_inbox_needs_refresh(&recipient_pk) {
            mark_recipient_inbox_refreshed(recipient_pk);
            let client_bg = client.clone();
            crate::platform::spawn::spawn_forever_catch_unwind(
                "dm_recipient_inbox_refresh",
                async move {
                    let _ = fetch_recipient_inbox_relays_network(&client_bg, recipient_pk).await;
                },
            );
        }
        return cached;
    }

    fetch_recipient_inbox_relays_network(client, recipient_pk).await
}

async fn recipient_inbox_relays_from_indexers(
    client: &nostr_sdk::client::Client,
    recipient_pk: PublicKey,
) -> Vec<nostr::types::url::RelayUrl> {
    let indexer_urls = relay::nip65::get_indexer_relay_urls();
    if indexer_urls.is_empty() {
        return Vec::new();
    }
    let relay_urls: Vec<nostr::types::url::RelayUrl> = indexer_urls
        .iter()
        .filter_map(|s| nostr::types::url::RelayUrl::parse(s).ok())
        .collect();
    if relay_urls.is_empty() {
        return Vec::new();
    }
    let filter = Filter::new()
        .author(recipient_pk)
        .kind(Kind::InboxRelays)
        .limit(1);
    let targets: Vec<_> = relay_urls
        .into_iter()
        .map(|u| (u, vec![filter.clone()]))
        .collect();
    match nostr_client::fetch_with_client(
        client,
        nostr_client::FetchTarget::Targeted(targets),
        nostr_client::FetchProfile::Fast,
    )
    .await
    {
        Ok(events) if !events.is_empty() => inbox_relays_from(events),
        _ => Vec::new(),
    }
}

/// The NIP-17 inbox relays of `pk`, for callers outside this module that
/// need to target a gift wrap (marketplace orders).
pub async fn inbox_relay_urls_for(
    client: &nostr_sdk::client::Client,
    pk: nostr::key::PublicKey,
) -> Vec<nostr::types::url::RelayUrl> {
    recipient_inbox_relays(client, pk).await
}

/// Relay URLs as strings, for `publish_queue::enqueue_targeted`.
fn relay_urls(relays: &[nostr::types::url::RelayUrl]) -> Vec<String> {
    relays.iter().map(|url| url.as_str().to_string()).collect()
}

/// The signed-in user's own inbox relays (their NIP-17 kind-10050 list),
/// falling back to their NIP-65 write relays ONLY when they have not
/// configured any kind-10050 inbox relays — never mixing public write relays
/// when kind-10050 relays exist.
async fn own_inbox_relay_urls(client: &nostr_sdk::client::Client) -> Vec<String> {
    let Ok(me) = nostr_client::get_cached_pubkey() else {
        return Vec::new();
    };
    let inbox = recipient_inbox_relays(client, me).await;
    if !inbox.is_empty() {
        return relay_urls(&inbox);
    }
    if let Some(dm_relays) = crate::stores::relay::nip65::USER_RELAY_METADATA
        .peek()
        .as_ref()
        .map(|metadata| metadata.dm_relays.clone())
        .filter(|relays| !relays.is_empty())
    {
        return dm_relays;
    }
    crate::stores::relay::nip65::USER_RELAY_METADATA
        .peek()
        .as_ref()
        .map(|metadata| {
            metadata
                .relays
                .iter()
                .filter(|relay| relay.write)
                .map(|relay| relay.url.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// Per-conversation and per-MLS-group last-read timestamps (unix seconds),
/// persisted to `platform::storage` per signed-in account.
pub static DM_LAST_READ: GlobalSignal<HashMap<String, u64>> = Signal::global(HashMap::new);

/// Currently active DM conversation key (when `/dms` has a thread open),
/// so background live delivery marks incoming messages read immediately
/// instead of incrementing unread badges or firing OS notifications.
pub static ACTIVE_DM_CONVERSATION: GlobalSignal<Option<String>> = Signal::global(|| None);

/// Delivery state of an outgoing NIP-17 DM rumor sent during this session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DmDeliveryStatus {
    Sending,
    Sent { relay_count: usize },
    Partial { ok: usize, total: usize },
    Failed(String),
}

/// Outgoing delivery metadata keyed by rumor `EventId` for delivery ticks,
/// relay inspection modals, and 1-tap retry without losing message text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DmDeliveryRecord {
    pub status: DmDeliveryStatus,
    pub relays: Vec<String>,
    pub conversation_key: String,
    pub content: String,
    pub reply_to: Option<EventId>,
    pub subject: Option<String>,
    pub expiration_secs: Option<u64>,
    /// Preserved original rumor (including kind-15 encrypted media tags & URL)
    /// so `retry_dm` re-sends the exact rumor rather than downgrading media to text.
    pub rumor: Option<UnsignedEvent>,
}

/// Session-local outgoing DM delivery tracking keyed by rumor `EventId`.
pub static DM_DELIVERY_STATUS: GlobalSignal<HashMap<EventId, DmDeliveryRecord>> =
    Signal::global(HashMap::new);

fn read_state_storage_key(pubkey_hex: &str) -> String {
    format!("nb_dm_last_read_v1:{}", pubkey_hex.to_ascii_lowercase())
}

fn mls_read_key(mls_group_id_hex: &str) -> String {
    format!("mls:{}", mls_group_id_hex.to_ascii_lowercase())
}

fn persist_read_state(map: &HashMap<String, u64>) {
    if let Some(pk) = auth_store::get_pubkey() {
        let _ = crate::platform::storage::set(&read_state_storage_key(&pk), map);
    }
}

fn compute_unread_for_messages(
    messages: &[ConversationMessage],
    our_pubkey_hex: &str,
    last_read: u64,
) -> usize {
    messages
        .iter()
        .filter(|m| {
            !m.sender().to_hex().eq_ignore_ascii_case(our_pubkey_hex)
                && m.created_at().as_secs() > last_read
        })
        .count()
}

/// Load persisted per-conversation last-read cursors for `pubkey_hex` and
/// recompute unread counts on any already-loaded conversations.
pub fn load_read_state(pubkey_hex: &str) {
    let loaded = crate::platform::storage::get::<HashMap<String, u64>>(
        &read_state_storage_key(pubkey_hex),
    )
    .unwrap_or_default();
    *DM_LAST_READ.write() = loaded.clone();
    let our_hex = pubkey_hex.to_ascii_lowercase();
    let mut conversations = CONVERSATIONS.resolve().data();
    let mut store = conversations.write();
    for convo in store.values_mut() {
        let last_read = loaded.get(&convo.pubkey).copied().unwrap_or(0);
        convo.unread_count = compute_unread_for_messages(&convo.messages, &our_hex, last_read);
    }
}

/// Mark a single DM conversation read up to `max(now, newest_message_ts)`.
pub fn mark_conversation_read(conversation_key: &str) {
    let newest_ts = CONVERSATIONS
        .resolve()
        .data()
        .peek()
        .get(conversation_key)
        .and_then(|c| c.messages.last())
        .map(|m| m.created_at().as_secs())
        .unwrap_or(0);
    let cursor = crate::platform::timestamp::now_secs().max(newest_ts);
    let snapshot = {
        let mut map = DM_LAST_READ.write();
        let entry = map.entry(conversation_key.to_string()).or_insert(0);
        if cursor > *entry {
            *entry = cursor;
        }
        map.clone()
    };
    if let Some(convo) = CONVERSATIONS.resolve().data().write().get_mut(conversation_key) {
        convo.unread_count = 0;
    }
    persist_read_state(&snapshot);
}

/// Mark all DM conversations and active MLS groups read.
pub fn mark_all_conversations_read() {
    let now = crate::platform::timestamp::now_secs();
    let snapshot = {
        let mut map = DM_LAST_READ.write();
        {
            let mut conversations = CONVERSATIONS.resolve().data();
            let mut store = conversations.write();
            for (key, convo) in store.iter_mut() {
                let newest = convo
                    .messages
                    .last()
                    .map(|m| m.created_at().as_secs())
                    .unwrap_or(0);
                let cursor = now.max(newest);
                let entry = map.entry(key.clone()).or_insert(0);
                if cursor > *entry {
                    *entry = cursor;
                }
                convo.unread_count = 0;
            }
        }
        for group in crate::stores::social::marmot_store::MARMOT_GROUPS.peek().iter() {
            let newest = crate::stores::social::marmot_store::MARMOT_MESSAGES
                .peek()
                .get(&group.mls_group_id_hex)
                .and_then(|msgs| msgs.last())
                .map(|m| m.created_at)
                .unwrap_or(0);
            let cursor = now.max(newest);
            let entry = map.entry(mls_read_key(&group.mls_group_id_hex)).or_insert(0);
            if cursor > *entry {
                *entry = cursor;
            }
        }
        map.clone()
    };
    persist_read_state(&snapshot);
}

/// Mark a Marmot MLS group read up to `max(now, newest_message_ts)`.
pub fn mark_mls_group_read(mls_group_id_hex: &str) {
    let newest = crate::stores::social::marmot_store::MARMOT_MESSAGES
        .peek()
        .get(mls_group_id_hex)
        .and_then(|msgs| msgs.last())
        .map(|m| m.created_at)
        .unwrap_or(0);
    let cursor = crate::platform::timestamp::now_secs().max(newest);
    let snapshot = {
        let mut map = DM_LAST_READ.write();
        let entry = map.entry(mls_read_key(mls_group_id_hex)).or_insert(0);
        if cursor > *entry {
            *entry = cursor;
        }
        map.clone()
    };
    persist_read_state(&snapshot);
}

/// Unread message count for a single Marmot MLS group.
pub fn mls_group_unread_count(mls_group_id_hex: &str) -> usize {
    let our_hex = auth_store::AUTH_STATE
        .read()
        .pubkey
        .clone()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let last_read = DM_LAST_READ
        .read()
        .get(&mls_read_key(mls_group_id_hex))
        .copied()
        .unwrap_or(0);
    crate::stores::social::marmot_store::MARMOT_MESSAGES
        .read()
        .get(mls_group_id_hex)
        .map(|msgs| {
            msgs.iter()
                .filter(|m| {
                    !m.sender_pubkey_hex.eq_ignore_ascii_case(&our_hex) && m.created_at > last_read
                })
                .count()
        })
        .unwrap_or(0)
}

/// Total unread count across all DM conversations, pending MLS Welcomes, and
/// unread MLS group messages. Drives navigation badges across desktop, tablet,
/// and mobile shells.
pub fn total_unread_count() -> usize {
    let dm_unread: usize = CONVERSATIONS
        .resolve()
        .data()
        .read()
        .values()
        .map(|c| c.unread_count)
        .sum();
    let pending_welcomes = crate::stores::social::marmot_store::MARMOT_PENDING_WELCOMES
        .read()
        .len();
    let our_hex = auth_store::AUTH_STATE
        .read()
        .pubkey
        .clone()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let last_read_map = DM_LAST_READ.read();
    let mls_msgs = crate::stores::social::marmot_store::MARMOT_MESSAGES.read();
    let mls_unread: usize = mls_msgs
        .iter()
        .map(|(gid, msgs)| {
            let last_read = last_read_map.get(&mls_read_key(gid)).copied().unwrap_or(0);
            msgs.iter()
                .filter(|m| {
                    !m.sender_pubkey_hex.eq_ignore_ascii_case(&our_hex) && m.created_at > last_read
                })
                .count()
        })
        .sum();
    dm_unread
        .saturating_add(pending_welcomes)
        .saturating_add(mls_unread)
}

/// Normalize one or more comma/whitespace-separated recipient pubkeys (`npub1…`
/// or 64-char hex) into the canonical sorted lowercase hex conversation key
/// `(conversation_key, sorted_peer_hexes)` matching [`classify_nip17_conversation`].
pub fn canonical_conversation_key(
    raw: &str,
    our_pubkey: Option<&str>,
) -> Result<(String, Vec<String>), String> {
    let our_hex = our_pubkey.and_then(|pk| PublicKey::parse(pk).ok().map(|p| p.to_hex()));
    let mut parsed: Vec<String> = Vec::new();
    for token in raw
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let pk = PublicKey::parse(token)
            .map_err(|e| format!("Invalid recipient pubkey '{}': {}", token, e))?;
        let hex = pk.to_hex();
        if !parsed.contains(&hex) {
            parsed.push(hex);
        }
    }
    if parsed.is_empty() {
        return Err("At least one valid recipient pubkey is required".to_string());
    }
    let mut peers: Vec<String> = match our_hex {
        Some(ref me) => {
            let without_me: Vec<String> = parsed.iter().filter(|p| *p != me).cloned().collect();
            if without_me.is_empty() {
                vec![me.clone()]
            } else {
                without_me
            }
        }
        None => parsed,
    };
    peers.sort();
    peers.dedup();
    let key = peers.join(",");
    Ok((key, peers))
}

/// True once at least one DM sync has completed in this session.
pub fn has_synced() -> bool {
    LAST_DM_SYNC.resolve().data().peek().as_secs() > 0
}

/// Clear DM caches (called on logout/account switch)
pub fn clear_caches() {
    CONVERSATIONS.resolve().data().write().clear();
    if dioxus_core::Runtime::try_current().is_some() {
        DECRYPTED_BY_PARTNER.resolve().clear_entries();
    }
    *LAST_DM_SYNC.resolve().data().write() = Timestamp::from(0);
    DM_LAST_READ.write().clear();
    *ACTIVE_DM_CONVERSATION.write() = None;
    DM_DELIVERY_STATUS.write().clear();
    get_decrypt_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    get_gift_wrap_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Represents a message in a conversation, handling NIP-04 and NIP-17
#[derive(Clone, Debug, PartialEq)]
pub enum ConversationMessage {
    /// NIP-04 legacy encrypted direct message
    Nip04 { event: Event },
    /// NIP-17 gift wrap message with unwrapped data
    Nip17 {
        gift_wrap: Event,
        rumor: UnsignedEvent,
        sender: PublicKey,
    },
}
impl ConversationMessage {
    /// Get a unique identifier for this message (for keying in UI lists)
    ///
    /// A NIP-17 message is identified by its rumor (the unsealed inner
    /// message): the sender and the receiver each hold a different gift wrap
    /// of the same rumor, so keying by the wrap id shows every message twice
    /// — once per copy — and dedup never matches the sender's own copy
    /// against the receiver's.
    pub fn id(&self) -> EventId {
        match self {
            Self::Nip04 { event } => event.id,
            // The rumor id is set before sealing; the wrap id is only a
            // fallback for a rumor that somehow lost it.
            Self::Nip17 { rumor, gift_wrap, .. } => rumor.id.unwrap_or(gift_wrap.id),
        }
    }
    /// Get the actual message timestamp (uses rumor timestamp for NIP-17)
    pub fn created_at(&self) -> Timestamp {
        match self {
            Self::Nip04 { event } => event.created_at,
            Self::Nip17 { rumor, .. } => rumor.created_at,
        }
    }
    /// Get the sender's public key
    pub fn sender(&self) -> PublicKey {
        match self {
            Self::Nip04 { event } => event.pubkey,
            Self::Nip17 { sender, .. } => *sender,
        }
    }
    /// Get the encryption type for display
    pub fn encryption_type(&self) -> &'static str {
        match self {
            Self::Nip04 { .. } => "NIP-04",
            Self::Nip17 { .. } => "NIP-17",
        }
    }
    pub fn tags(&self) -> &nostr::event::Tags {
        match self {
            Self::Nip04 { event } => &event.tags,
            Self::Nip17 { rumor, .. } => &rumor.tags,
        }
    }
    /// If this is a NIP-17 kind-15 encrypted media attachment, return its parsed metadata.
    pub fn encrypted_file_attachment(
        &self,
    ) -> Option<nostrblue_protocol::nip17_media::Nip17FileAttachment> {
        match self {
            Self::Nip17 { rumor, .. }
                if rumor.kind.as_u16()
                    == nostrblue_protocol::nip17_media::KIND_ENCRYPTED_FILE_MESSAGE =>
            {
                nostrblue_protocol::nip17_media::parse_nip17_file_attachment(
                    &rumor.content,
                    &rumor.tags,
                )
            }
            _ => None,
        }
    }
    /// Optional NIP-17 reply-to rumor ID (`e` tag on kind 14/15).
    pub fn reply_to_id(&self) -> Option<EventId> {
        self.tags()
            .iter()
            .find(|t| t.kind() == "e")
            .and_then(|t| t.content())
            .and_then(|hex| EventId::from_hex(hex).ok())
    }
    /// NIP-40 expiration timestamp (unix seconds) if this message carries an
    /// `expiration` tag on its inner rumor (NIP-17) or event (NIP-04).
    pub fn expiration_at(&self) -> Option<u64> {
        self.tags()
            .iter()
            .find(|t| t.kind() == "expiration")
            .and_then(|t| t.content())
            .and_then(|s| s.parse::<u64>().ok())
    }
    /// True if this message carries a NIP-40 `expiration` tag in the past.
    pub fn is_expired(&self) -> bool {
        self.expiration_at()
            .is_some_and(|exp| exp <= crate::platform::timestamp::now_secs())
    }
}

/// Check whether an unwrapped NIP-17 rumor has passed its NIP-40 `expiration`.
fn is_rumor_expired(rumor: &UnsignedEvent) -> bool {
    rumor
        .tags
        .iter()
        .find(|t| t.kind() == "expiration")
        .and_then(|t| t.content())
        .and_then(|s| s.parse::<u64>().ok())
        .is_some_and(|exp| exp <= crate::platform::timestamp::now_secs())
}

/// Represents a 1:1 or multi-party NIP-17 DM conversation
#[derive(Clone, Debug, PartialEq)]
pub struct Conversation {
    /// Canonical conversation key: peer hex pubkey for 1:1, or sorted
    /// comma-joined peer hex pubkeys for multi-party NIP-17 group DMs.
    pub pubkey: String,
    /// Peer hex pubkeys participating in this conversation (excluding self,
    /// or `[self]` for a note-to-self conversation).
    pub participants: Vec<String>,
    /// Optional NIP-17 `subject` tag for group chats.
    pub subject: Option<String>,
    /// Timestamp of the message that set `subject` so older replays cannot overwrite newer subjects.
    pub subject_updated_at: u64,
    pub messages: Vec<ConversationMessage>,
    /// Gift-wrapped NIP-17 kind-7 reactions keyed by target rumor `EventId`.
    pub reactions: HashMap<EventId, Vec<(PublicKey, String)>>,
    /// Timestamp per `(target_id, sender)` reaction so older replays never overwrite newer reactions.
    pub reaction_timestamps: HashMap<(EventId, PublicKey), u64>,
    pub unread_count: usize,
}
impl Conversation {
    pub fn is_group(&self) -> bool {
        self.participants.len() > 1
    }
    fn new_for_key(key: String, participants: Vec<String>, subject: Option<String>) -> Self {
        let participants = if participants.is_empty() {
            key.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        } else {
            participants
        };
        Self {
            pubkey: key,
            participants,
            subject,
            subject_updated_at: 0,
            messages: Vec::new(),
            reactions: HashMap::new(),
            reaction_timestamps: HashMap::new(),
            unread_count: 0,
        }
    }
}
/// Store for DM conversations with fine-grained reactivity
#[derive(Clone, Debug, PartialEq, Default, Store)]
pub struct ConversationsStore {
    pub data: HashMap<String, Conversation>,
}
/// Global store to track DM conversations
pub static CONVERSATIONS: dioxus_stores::GlobalStore<ConversationsStore> =
    Global::new(ConversationsStore::default);

/// O(1) per-partner reactive store of decrypted messages indexed by partner pubkey.
///
/// Using [`GlobalEntityStore`] ensures that decrypting or receiving a message in
/// one conversation dirties ONLY that partner's subscribers instead of waking
/// every mounted conversation view.
pub static DECRYPTED_BY_PARTNER: GlobalEntityStore<String, Vec<(ConversationMessage, String)>> =
    Global::new(|| EntityMap::new(512));

/// Read a single partner's decrypted messages with O(1) per-partner reactivity.
pub fn get_decrypted_for_partner_tracked(partner: &str) -> Vec<(ConversationMessage, String)> {
    DECRYPTED_BY_PARTNER
        .resolve()
        .get_tracked(partner)
        .unwrap_or_default()
}

/// Merge a batch of decrypted messages into `DECRYPTED_BY_PARTNER[partner]`.
///
/// Preserves any live-streamed messages that arrived while async decryption was
/// in flight, deduplicating by message ID and sorting chronologically.
pub fn merge_decrypted_for_partner(
    partner: String,
    decrypted: Vec<(ConversationMessage, String)>,
) {
    let store = DECRYPTED_BY_PARTNER.resolve();
    let mut merged = store.peek_entry(&partner).unwrap_or_default();
    let mut seen: std::collections::HashSet<EventId> =
        merged.iter().map(|(m, _)| m.id()).collect();
    for (msg, content) in decrypted {
        if seen.insert(msg.id()) {
            merged.push((msg, content));
        }
    }
    merged.sort_by_key(|(m, _)| m.created_at());
    store.insert_entry(partner, merged);
}

/// Store tracking the timestamp of the last DM sync, used as the
/// `.since()` bound for live subscriptions and the local DB queries
/// that recover self-sent events (which are invisible to the SDK's
/// live `ClientNotification::Event` stream).
#[derive(Clone, Debug, PartialEq, Default, Store)]
pub struct LastDmSyncStore {
    pub data: Timestamp,
}

/// NIP-59 randomizes a gift wrap's `created_at` up to two days into the
/// past; fetching since the last sync alone would miss those.
const NIP59_RANDOMIZATION_WINDOW_SECS: u64 = 48 * 60 * 60;

/// The lower bound for a DM fetch given the last sync time: the sync minus
/// the randomization window. A never-synced client (epoch) fetches
/// everything up to the filters' limits.
fn dm_fetch_since(last_sync: Timestamp) -> Timestamp {
    let last = last_sync.as_secs();
    if last == 0 {
        return Timestamp::from(0);
    }
    Timestamp::from(last.saturating_sub(NIP59_RANDOMIZATION_WINDOW_SECS))
}

/// Global store for the last DM sync timestamp.
pub static LAST_DM_SYNC: dioxus_stores::GlobalStore<LastDmSyncStore> =
    Global::new(LastDmSyncStore::default);

/// Look up the partner pubkey for an event. For NIP-17 gift wraps, the
/// unwrapped rumor must already have happened by the caller.
fn determine_partner_pubkey(
    event: &Event,
    our_pubkey: &str,
    rumor_p_tag: Option<&str>,
) -> Option<String> {
    if event.kind == Kind::GiftWrap {
        // For NIP-17 the caller already unwrapped. Use the rumor p-tag
        // (the other party, when we sent) or fall back to the rumor author
        // (the other party, when we received).
        if let Some(p) = rumor_p_tag
            && !p.is_empty() {
                return Some(p.to_string());
            }
        None
    } else if event.pubkey.to_string() == our_pubkey {
        event
            .tags
            .iter()
            .find(|tag| tag.kind() == "p")
            .and_then(|tag| tag.content())
            .map(|s| s.to_string())
            .filter(|s| !s.is_empty())
    } else {
        // Incoming NIP-04 event: require an explicit `p` tag addressed to our
        // pubkey so unrelated/eavesdropped kind-4 events are never admitted.
        let addressed_to_us = event.tags.iter().any(|tag| {
            tag.kind() == "p"
                && tag
                    .content()
                    .is_some_and(|p| p.eq_ignore_ascii_case(our_pubkey))
        });
        if addressed_to_us {
            Some(event.pubkey.to_string())
        } else {
            None
        }
    }
}

/// Classify a NIP-17 rumor (kind 14, kind 15, or gift-wrapped kind 7 reaction)
/// into `(conversation_key, sorted_peer_participants, optional_subject)`.
///
/// Security check: rejects rumors where `our_pubkey` is neither the verified
/// seal sender nor present in the rumor's `p` tags (prevents forged injection
/// into unrelated conversations).
pub(crate) fn classify_nip17_conversation(
    rumor: &UnsignedEvent,
    sender: PublicKey,
    our_pubkey: &str,
) -> Option<(String, Vec<String>, Option<String>)> {
    let our_pk = PublicKey::parse(our_pubkey).ok()?;
    let our_hex = our_pk.to_hex();
    let sender_hex = sender.to_hex();

    let mut all_p_hex: Vec<String> = Vec::new();
    for tag in rumor.tags.iter() {
        if tag.kind() == "p"
            && let Some(raw) = tag.content()
                && let Ok(pk) = PublicKey::parse(raw) {
                    let h = pk.to_hex();
                    if !all_p_hex.contains(&h) {
                        all_p_hex.push(h);
                    }
                }
    }

    // Verify we are actually a participant (either sender or tagged recipient).
    let we_are_participant = sender_hex == our_hex || all_p_hex.iter().any(|p| p == &our_hex);
    if !we_are_participant {
        return None;
    }

    let mut peers: Vec<String> = Vec::new();
    if sender_hex != our_hex {
        peers.push(sender_hex);
    }
    for p in all_p_hex {
        if p != our_hex && !peers.contains(&p) {
            peers.push(p);
        }
    }
    peers.sort();
    peers.dedup();
    if peers.is_empty() {
        // Self-DM (note to self)
        peers.push(our_hex);
    }

    let subject = rumor
        .tags
        .iter()
        .find(|t| t.kind() == "subject")
        .and_then(|t| t.content())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let key = peers.join(",");
    Some((key, peers, subject))
}

/// Insert a single message into the right conversation, with dedup and sort.
pub fn upsert_message(msg: ConversationMessage, partner_pubkey: String) {
    upsert_message_with_meta(msg, partner_pubkey, Vec::new(), None);
}

fn upsert_message_with_meta(
    msg: ConversationMessage,
    conversation_key: String,
    participants: Vec<String>,
    subject: Option<String>,
) {
    if msg.is_expired() {
        return;
    }
    let our_hex = auth_store::get_pubkey()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let is_mine = !our_hex.is_empty() && msg.sender().to_hex().eq_ignore_ascii_case(&our_hex);
    let is_active = ACTIVE_DM_CONVERSATION.peek().as_deref() == Some(conversation_key.as_str());
    let msg_ts = msg.created_at().as_secs();

    let mut updated_read_snapshot = None;
    if is_mine || is_active {
        let mut map = DM_LAST_READ.write();
        let entry = map.entry(conversation_key.clone()).or_insert(0);
        if msg_ts > *entry {
            *entry = msg_ts;
            updated_read_snapshot = Some(map.clone());
        }
    }
    if let Some(snapshot) = updated_read_snapshot {
        persist_read_state(&snapshot);
    }

    let last_read = DM_LAST_READ
        .peek()
        .get(&conversation_key)
        .copied()
        .unwrap_or(0);

    let mut conversations = CONVERSATIONS.resolve().data();
    let mut store = conversations.write();
    let convo = store
        .entry(conversation_key.clone())
        .or_insert_with(|| Conversation::new_for_key(conversation_key.clone(), participants, subject.clone()));
    if subject.is_some() && msg_ts >= convo.subject_updated_at {
        convo.subject = subject;
        convo.subject_updated_at = msg_ts;
    }
    convo.messages.retain(|m| !m.is_expired());
    if !convo.messages.iter().any(|m| m.id() == msg.id()) {
        convo.messages.push(msg);
        convo.messages.sort_by_key(|m| m.created_at());
    }
    convo.unread_count = if is_active {
        0
    } else {
        compute_unread_for_messages(&convo.messages, &our_hex, last_read)
    };
}

fn upsert_dm_reaction(
    conversation_key: String,
    participants: Vec<String>,
    target_id: EventId,
    sender: PublicKey,
    content: String,
    created_at: u64,
) {
    let mut conversations = CONVERSATIONS.resolve().data();
    let mut store = conversations.write();
    let convo = store
        .entry(conversation_key.clone())
        .or_insert_with(|| Conversation::new_for_key(conversation_key, participants, None));
    let ts_key = (target_id, sender);
    if convo
        .reaction_timestamps
        .get(&ts_key)
        .is_some_and(|&prev| created_at < prev)
    {
        return;
    }
    convo.reaction_timestamps.insert(ts_key, created_at);
    let list = convo.reactions.entry(target_id).or_default();
    if let Some(existing) = list.iter_mut().find(|(pk, _)| *pk == sender) {
        existing.1 = content;
    } else {
        list.push((sender, content));
    }
}

/// Build the optimistic conversation entry for a DM we just sent, from the
/// pieces `send_dm` already holds: the kind-14/15 rumor and our own copy of the
/// gift wrap. Returns the message and its canonical conversation key in the
/// same shape [`upsert_raw_event`] produces when the relays later hand our copy
/// back — both stores dedup by rumor id, so the live copy collapses into this one.
#[cfg(test)]
fn build_sent_dm(
    rumor: &UnsignedEvent,
    sender_gift_wrap: Event,
    sender: PublicKey,
    recipient: PublicKey,
) -> Option<(ConversationMessage, String)> {
    build_sent_dm_multi(rumor, sender_gift_wrap, sender, &[recipient])
}

fn build_sent_dm_multi(
    rumor: &UnsignedEvent,
    sender_gift_wrap: Event,
    sender: PublicKey,
    recipients: &[PublicKey],
) -> Option<(ConversationMessage, String)> {
    let valid_kind = rumor.kind == Kind::PrivateDirectMessage
        || rumor.kind.as_u16() == nostrblue_protocol::nip17_media::KIND_ENCRYPTED_FILE_MESSAGE;
    if !valid_kind || rumor.id.is_none() || rumor.pubkey != sender || recipients.is_empty() {
        return None;
    }
    let (key, peers, _) = classify_nip17_conversation(rumor, sender, &sender.to_hex())?;
    for r in recipients {
        let r_hex = r.to_hex();
        if r_hex != sender.to_hex() && !peers.contains(&r_hex) {
            return None;
        }
    }
    Some((
        ConversationMessage::Nip17 {
            gift_wrap: sender_gift_wrap,
            rumor: rumor.clone(),
            sender,
        },
        key,
    ))
}

/// Classify an event (NIP-04 or NIP-17), unwrap the gift wrap if needed,
/// upsert into `CONVERSATIONS`. Returns `(conversation_key, message)` on
/// success so live callers can decrypt and render using the actual unwrapped
/// message (whose `id()` is the rumor ID for NIP-17, not the outer wrap ID).
pub async fn upsert_raw_event(
    event: Event,
    our_pubkey: &str,
    _client: &nostr_sdk::client::Client,
) -> Result<Option<(String, ConversationMessage)>, String> {
    if event.kind == Kind::GiftWrap {
        let signer = crate::stores::signer::get_signer()
            .ok_or("No signer available")?
            .as_nostr_signer();
        let unwrapped = unwrap_gift_wrap_cached(&*signer, &event)
            .await
            .map_err(|e| format!("unwrap_gift_wrap: {}", e))?;

        // Route Marmot MLS kind-444 Welcomes directly to marmot_store so both
        // DMs and MLS invites share one live kind-1059 stream & unwrap cache.
        if unwrapped.rumor.kind.as_u16() == nostrblue_marmot::marmot::KIND_WELCOME_RUMOR {
            crate::stores::social::marmot_store::ingest_unwrapped_welcome(
                event.id.to_hex(),
                &unwrapped,
            );
            return Ok(None);
        }

        let Some((convo_key, participants, subject)) =
            classify_nip17_conversation(&unwrapped.rumor, unwrapped.sender, our_pubkey)
        else {
            log::warn!(
                "Ignoring NIP-17 gift wrap {}: current user is not a rumor participant",
                event.id
            );
            return Ok(None);
        };

        if unwrapped.rumor.kind == Kind::Reaction {
            if let Some(target_id) = unwrapped
                .rumor
                .tags
                .iter()
                .find(|t| t.kind() == "e")
                .and_then(|t| t.content())
                .and_then(|hex| EventId::from_hex(hex).ok())
            {
                let emoji = if unwrapped.rumor.content.trim().is_empty() {
                    "+".to_string()
                } else {
                    unwrapped.rumor.content.trim().to_string()
                };
                upsert_dm_reaction(
                    convo_key,
                    participants,
                    target_id,
                    unwrapped.sender,
                    emoji,
                    unwrapped.rumor.created_at.as_secs(),
                );
            }
            return Ok(None);
        }

        if is_rumor_expired(&unwrapped.rumor) {
            return Ok(None);
        }

        let is_dm_kind = unwrapped.rumor.kind == Kind::PrivateDirectMessage
            || unwrapped.rumor.kind.as_u16()
                == nostrblue_protocol::nip17_media::KIND_ENCRYPTED_FILE_MESSAGE;
        if !is_dm_kind {
            return Ok(None);
        }

        let msg = ConversationMessage::Nip17 {
            gift_wrap: event,
            rumor: unwrapped.rumor,
            sender: unwrapped.sender,
        };
        upsert_message_with_meta(msg.clone(), convo_key.clone(), participants, subject);
        Ok(Some((convo_key, msg)))
    } else if event.kind == Kind::EncryptedDirectMessage {
        let msg = ConversationMessage::Nip04 { event };
        if msg.is_expired() {
            return Ok(None);
        }
        let ConversationMessage::Nip04 { event } = msg else {
            unreachable!();
        };
        let raw_partner = determine_partner_pubkey(&event, our_pubkey, None)
            .ok_or_else(|| "Could not determine partner pubkey".to_string())?;
        let partner = PublicKey::parse(&raw_partner)
            .map(|p| p.to_hex())
            .unwrap_or(raw_partner);
        let msg = ConversationMessage::Nip04 { event };
        upsert_message(msg.clone(), partner.clone());
        Ok(Some((partner, msg)))
    } else {
        Ok(None)
    }
}

/// Process a single event from an always-on live DM/Welcome subscription.
/// Upserts into `CONVERSATIONS` (or dispatches Marmot Welcomes), decrypts
/// immediately if the conversation is currently active, fires a
/// privacy-preserving OS notification if inactive and inbound, and recovers
/// any self-sent events from the local DB.
pub async fn handle_live_dm_event(
    event: Event,
    our_pk_str: String,
    client: std::sync::Arc<nostr_sdk::client::Client>,
) {
    let session_gen = auth_store::session_generation();
    let our_pk = match PublicKey::parse(&our_pk_str) {
        Ok(pk) => pk,
        Err(e) => {
            log::warn!("Invalid pubkey in handle_live_dm_event: {}", e);
            return;
        }
    };
    let our_hex = our_pk.to_hex();

    let (partner, upserted_msg) = match upsert_raw_event(event, &our_hex, &client).await {
        Ok(Some(pair)) => pair,
        Ok(None) => return,
        Err(e) => {
            log::warn!("upsert_raw_event failed: {}", e);
            return;
        }
    };
    if !auth_store::session_current(session_gen) {
        return;
    }

    let is_active = ACTIVE_DM_CONVERSATION.peek().as_deref() == Some(partner.as_str());
    let is_inbound = !upserted_msg.sender().to_hex().eq_ignore_ascii_case(&our_hex);

    if is_active {
        if let Ok(content) = decrypt_dm(&upserted_msg).await {
            if !auth_store::session_current(session_gen) {
                return;
            }
            upsert_decrypted(partner.clone(), upserted_msg.clone(), content);
        }
    } else if is_inbound {
        crate::platform::os_notify::send(
            crate::platform::os_notify::NotifyKind::DirectMessage,
            "New direct message",
            "You received an encrypted message",
            Some("/dms"),
            false,
        );
    }

    let mut last_sync = *LAST_DM_SYNC.resolve().data().peek();
    if let Some(cursor_secs) = crate::stores::subscription_coordinator::holder_since_for_client(
        "dms:live",
        &client,
    )
    .await
    {
        let cursor_ts = Timestamp::from(cursor_secs);
        if cursor_ts > last_sync {
            last_sync = cursor_ts;
        }
    }
    let since = dm_fetch_since(last_sync);
    if let Ok(events) = fetch_self_sent_dms(&client, our_pk, since).await {
        for e in events {
            if !auth_store::session_current(session_gen) {
                return;
            }
            let _ = upsert_raw_event(e, &our_hex, &client).await;
        }
    }
    if !auth_store::session_current(session_gen) {
        return;
    }

    *LAST_DM_SYNC.resolve().data().write() = Timestamp::now();
}

/// Append a decrypted message to `DECRYPTED_BY_PARTNER[partner]`.
/// Dedups by event id and keeps the list sorted by timestamp, dirtying only `partner`.
pub fn upsert_decrypted(partner: String, msg: ConversationMessage, content: String) {
    let store = DECRYPTED_BY_PARTNER.resolve();
    let mut list = store.peek_entry(&partner).unwrap_or_default();
    if list.iter().any(|(m, _)| m.id() == msg.id()) {
        return;
    }
    list.push((msg, content));
    list.sort_by_key(|(m, _)| m.created_at());
    store.insert_entry(partner, list);
}

/// Pull self-sent DM events from the local database. The SDK's live
/// `ClientNotification::Event` stream does NOT include events this
/// client sent (`pool/mod.rs:40-58`), so we recover them by querying
/// the local database. Two queries are required:
///   - NIP-04 DMs we sent: filter by `author(our_pk)` and kind 4
///   - NIP-17 gift wraps we sent: filter by `#p=our_pk` and kind 1059
///     (the sender's own copy has a random ephemeral `pubkey` field,
///     not ours — see `EventBuilder::gift_wrap_from_seal` in
///     `nostr/src/event/builder.rs:1474-1507`)
pub async fn fetch_self_sent_dms(
    client: &nostr_sdk::client::Client,
    our_pk: PublicKey,
    since: Timestamp,
) -> Result<Vec<Event>, String> {
    let nip04 = Filter::new()
        .author(our_pk)
        .kind(Kind::EncryptedDirectMessage)
        .since(since)
        .limit(200);
    let gw = Filter::new()
        .kind(Kind::GiftWrap)
        .pubkey(our_pk)
        .since(since)
        .limit(200);
    let (a, b) = tokio::join!(
        client.database().query(nip04),
        client.database().query(gw),
    );
    let mut events: Vec<Event> = Vec::new();
    if let Ok(ev) = a {
        events.extend(ev);
    }
    if let Ok(ev) = b {
        events.extend(ev);
    }
    Ok(events)
}
/// Initialize DMs by fetching conversations from relays
pub async fn init_dms() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    log::info!("Loading DMs for {}", pubkey_str);
    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "init_dms",
    )
    .await;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    if DM_LAST_READ.peek().is_empty() {
        load_read_state(&pubkey_str);
    }
    let our_hex = pubkey.to_hex();
    let dm_relays = relay::specialty::ensure_dm_relays_connected(&client).await;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    if dm_relays.is_empty() {
        return Err("No DM relays could be connected".to_string());
    }
    log::info!(
        "Using {} connected DM relays: {:?}",
        dm_relays.len(),
        dm_relays
    );
    // Resume from the last sync, widened by the NIP-59 randomization window:
    // gift wraps and seals carry a `created_at` up to two days in the past,
    // so a fetch since the exact last sync misses every wrap randomized
    // before it. Incremental fetches MERGE into existing conversations so
    // threads older than 48 hours are never dropped on refresh.
    let mut last_sync = *LAST_DM_SYNC.resolve().data().peek();
    if let Some(cursor_secs) = crate::stores::subscription_coordinator::holder_since_for_client(
        "dms:live",
        &client,
    )
    .await
    {
        let cursor_ts = Timestamp::from(cursor_secs);
        if cursor_ts > last_sync {
            last_sync = cursor_ts;
        }
    }
    let since = dm_fetch_since(last_sync);
    let received_nip04 = Filter::new()
        .kind(Kind::EncryptedDirectMessage)
        .pubkey(pubkey)
        .since(since)
        .limit(200);
    let sent_nip04 = Filter::new()
        .kind(Kind::EncryptedDirectMessage)
        .author(pubkey)
        .since(since)
        .limit(200);
    let nip17_all = Filter::new()
        .kind(Kind::GiftWrap)
        .pubkey(pubkey)
        .since(since)
        .limit(300);
    let (received_nip04_result, sent_nip04_result, nip17_all_result) = tokio::join!(
        relay::connection::fetch_events_from_relays(
            &client,
            received_nip04,
            dm_relays.clone(),
            Duration::from_secs(10)
        ),
        relay::connection::fetch_events_from_relays(
            &client,
            sent_nip04,
            dm_relays.clone(),
            Duration::from_secs(10)
        ),
        relay::connection::fetch_events_from_relays(
            &client,
            nip17_all,
            dm_relays.clone(),
            Duration::from_secs(10)
        )
    );
    let mut all_messages = Vec::new();
    if let Ok(events) = received_nip04_result {
        log::info!("Fetched {} received NIP-04 DMs", events.len());
        all_messages.extend(events);
    } else if let Err(e) = received_nip04_result {
        log::error!("Failed to fetch received NIP-04 DMs: {}", e);
    }
    if let Ok(events) = sent_nip04_result {
        log::info!("Fetched {} sent NIP-04 DMs", events.len());
        all_messages.extend(events);
    } else if let Err(e) = sent_nip04_result {
        log::error!("Failed to fetch sent NIP-04 DMs: {}", e);
    }
    if let Ok(events) = nip17_all_result {
        log::info!(
            "Fetched {} NIP-17 DMs (gift wraps - both received and sent)",
            events.len()
        );
        all_messages.extend(events);
    } else if let Err(e) = nip17_all_result {
        log::error!("Failed to fetch NIP-17 DMs: {}", e);
    }
    log::info!("Loaded {} total DM events", all_messages.len());
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    let gift_signer = crate::stores::signer::get_signer().map(|s| s.as_nostr_signer());
    // Seed from existing conversations so incremental refreshes never wipe
    // older threads.
    let mut conversations: HashMap<String, Conversation> =
        CONVERSATIONS.resolve().data().peek().clone();
    let mut seen_msg_ids: HashMap<String, std::collections::HashSet<EventId>> = conversations
        .iter()
        .map(|(k, c)| (k.clone(), c.messages.iter().map(|m| m.id()).collect()))
        .collect();
    for msg in all_messages {
        if !auth_store::session_current(session_gen) {
            return Ok(());
        }
        if msg.kind == Kind::GiftWrap {
            let Some(ref signer) = gift_signer else {
                log::error!("Failed to unwrap gift wrap: no signer available");
                continue;
            };
            match unwrap_gift_wrap_cached(&**signer, &msg).await {
                Ok(unwrapped) => {
                    if !auth_store::session_current(session_gen) {
                        return Ok(());
                    }
                    if unwrapped.rumor.kind.as_u16()
                        == nostrblue_marmot::marmot::KIND_WELCOME_RUMOR
                    {
                        crate::stores::social::marmot_store::ingest_unwrapped_welcome(
                            msg.id.to_hex(),
                            &unwrapped,
                        );
                        continue;
                    }
                    let Some((convo_key, participants, subject)) =
                        classify_nip17_conversation(&unwrapped.rumor, unwrapped.sender, &our_hex)
                    else {
                        log::warn!(
                            "Skipping NIP-17 gift wrap {}: current user is not a rumor participant",
                            msg.id
                        );
                        continue;
                    };

                    if unwrapped.rumor.kind == Kind::Reaction {
                        if let Some(target_id) = unwrapped
                            .rumor
                            .tags
                            .iter()
                            .find(|t| t.kind() == "e")
                            .and_then(|t| t.content())
                            .and_then(|hex| EventId::from_hex(hex).ok())
                        {
                            let emoji = if unwrapped.rumor.content.trim().is_empty() {
                                "+".to_string()
                            } else {
                                unwrapped.rumor.content.trim().to_string()
                            };
                            let react_ts = unwrapped.rumor.created_at.as_secs();
                            let convo = conversations.entry(convo_key.clone()).or_insert_with(|| {
                                Conversation::new_for_key(convo_key.clone(), participants, subject)
                            });
                            let ts_key = (target_id, unwrapped.sender);
                            if convo
                                .reaction_timestamps
                                .get(&ts_key)
                                .is_some_and(|&prev| react_ts < prev)
                            {
                                continue;
                            }
                            convo.reaction_timestamps.insert(ts_key, react_ts);
                            let list = convo.reactions.entry(target_id).or_default();
                            if let Some(existing) =
                                list.iter_mut().find(|(pk, _)| *pk == unwrapped.sender)
                            {
                                existing.1 = emoji;
                            } else {
                                list.push((unwrapped.sender, emoji));
                            }
                        }
                        continue;
                    }

                    if is_rumor_expired(&unwrapped.rumor) {
                        continue;
                    }

                    let is_dm_kind = unwrapped.rumor.kind == Kind::PrivateDirectMessage
                        || unwrapped.rumor.kind.as_u16()
                            == nostrblue_protocol::nip17_media::KIND_ENCRYPTED_FILE_MESSAGE;
                    if !is_dm_kind {
                        continue;
                    }

                    let msg_ts = unwrapped.rumor.created_at.as_secs();
                    let conversation_msg = ConversationMessage::Nip17 {
                        gift_wrap: msg,
                        rumor: unwrapped.rumor,
                        sender: unwrapped.sender,
                    };
                    if !seen_msg_ids
                        .entry(convo_key.clone())
                        .or_default()
                        .insert(conversation_msg.id())
                    {
                        continue;
                    }
                    let convo = conversations.entry(convo_key.clone()).or_insert_with(|| {
                        Conversation::new_for_key(convo_key.clone(), participants, subject.clone())
                    });
                    if subject.is_some() && msg_ts >= convo.subject_updated_at {
                        convo.subject = subject;
                        convo.subject_updated_at = msg_ts;
                    }
                    convo.messages.push(conversation_msg);
                }
                Err(e) => {
                    log::error!("Failed to unwrap gift wrap: {}", e);
                    continue;
                }
            }
        } else {
            let candidate = ConversationMessage::Nip04 { event: msg };
            if candidate.is_expired() {
                continue;
            }
            let ConversationMessage::Nip04 { event: msg } = candidate else {
                unreachable!();
            };
            let raw_other = if msg.pubkey.to_hex().eq_ignore_ascii_case(&our_hex) {
                msg.tags
                    .iter()
                    .find(|tag| tag.kind() == "p")
                    .and_then(|tag| tag.content())
                    .unwrap_or_default()
                    .to_string()
            } else {
                msg.pubkey.to_hex()
            };
            if raw_other.is_empty() {
                continue;
            }
            let other_pubkey = PublicKey::parse(&raw_other)
                .map(|p| p.to_hex())
                .unwrap_or(raw_other);
            let conversation_msg = ConversationMessage::Nip04 { event: msg };
            if !seen_msg_ids
                .entry(other_pubkey.clone())
                .or_default()
                .insert(conversation_msg.id())
            {
                continue;
            }
            conversations
                .entry(other_pubkey.clone())
                .or_insert_with(|| {
                    Conversation::new_for_key(
                        other_pubkey.clone(),
                        vec![other_pubkey.clone()],
                        None,
                    )
                })
                .messages
                .push(conversation_msg);
        }
    }
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    let last_read_map = DM_LAST_READ.peek().clone();
    let active_key = ACTIVE_DM_CONVERSATION.peek().clone();
    for conversation in conversations.values_mut() {
        conversation.messages.retain(|m| !m.is_expired());
        conversation.messages.sort_by_key(|a| a.created_at());
        if active_key.as_deref() == Some(conversation.pubkey.as_str()) {
            conversation.unread_count = 0;
        } else {
            let last_read = last_read_map.get(&conversation.pubkey).copied().unwrap_or(0);
            conversation.unread_count =
                compute_unread_for_messages(&conversation.messages, &our_hex, last_read);
        }
    }
    log::info!("Organized into {} conversations", conversations.len());
    *CONVERSATIONS.resolve().data().write() = conversations;
    *LAST_DM_SYNC.resolve().data().write() = Timestamp::now();
    Ok(())
}

/// Send an encrypted DM to a recipient (NIP-17 compliant with sender copy)
/// Returns PublishResult with combined relay statistics from both gift wraps
///
/// Per NIP-17, this sends to inbox relays (Kind 10050) for privacy:
/// - Receiver's gift wrap -> recipient's NIP-17 relays (via SDK gossip routing)
/// - Sender's copy -> sender's NIP-17 relays (via SDK gossip routing)
///
/// The SDK's gossip feature automatically routes gift wraps to the correct
/// NIP-17 relays based on the p-tag, eliminating the need for manual relay fetching.
/// Build a clean NIP-17 kind-14 rumor without NIP-89 client fingerprinting tags,
/// optionally attaching NIP-17 reply (`e`), NIP-14 group `subject`, and NIP-40
/// disappearing-message `expiration` (`now + expiration_secs`).
pub(crate) fn build_nip17_rumor(
    sender_pk: PublicKey,
    recipients: &[PublicKey],
    content: String,
    reply_to: Option<EventId>,
    subject: Option<&str>,
) -> UnsignedEvent {
    build_nip17_rumor_with_expiration(sender_pk, recipients, content, reply_to, subject, None)
}

pub(crate) fn build_nip17_rumor_with_expiration(
    sender_pk: PublicKey,
    recipients: &[PublicKey],
    content: String,
    reply_to: Option<EventId>,
    subject: Option<&str>,
    expiration_secs: Option<u64>,
) -> UnsignedEvent {
    use nostr::event::{EventBuilder, FinalizeUnsignedEvent, Tag};
    let mut tags: Vec<Tag> = recipients.iter().map(|pk| Tag::public_key(*pk)).collect();
    if let Some(reply_id) = reply_to {
        tags.push(Tag::event(reply_id));
    }
    if let Some(subj) = subject.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("subject", [subj.to_string()]));
    }
    if let Some(ttl) = expiration_secs.filter(|&s| s > 0) {
        let expires_at = crate::platform::timestamp::now_secs().saturating_add(ttl);
        tags.push(Tag::custom("expiration", [expires_at.to_string()]));
    }
    let mut rumor = EventBuilder::new(Kind::PrivateDirectMessage, content)
        .tags(tags)
        .finalize_unsigned(sender_pk);
    rumor.ensure_id();
    rumor
}

/// Send an encrypted NIP-17 DM to a 1:1 recipient OR comma-separated multi-party
/// conversation key, optionally with a reply target (`e` tag) and group `subject`.
pub async fn send_dm(recipient_pubkey: String, content: String) -> Result<PublishResult, String> {
    let subject = get_conversation(&recipient_pubkey).and_then(|c| c.subject);
    send_dm_full(recipient_pubkey, content, None, subject, None).await
}

struct ResolvedNip17Delivery {
    sender_pk: PublicKey,
    recipient_pks: Vec<PublicKey>,
    recipient_targets: Vec<(PublicKey, Vec<String>)>,
    own_urls: Vec<String>,
    signer_arc: std::sync::Arc<dyn crate::stores::signer::BlueSigner>,
}

async fn resolve_nip17_delivery(
    conversation_key: &str,
) -> Result<ResolvedNip17Delivery, String> {
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let mut recipient_pks: Vec<PublicKey> = Vec::new();
    for raw in conversation_key.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let pk = PublicKey::parse(raw)
            .map_err(|e| format!("Invalid recipient pubkey '{}': {}", raw, e))?;
        if !recipient_pks.contains(&pk) {
            recipient_pks.push(pk);
        }
    }
    if recipient_pks.is_empty() {
        return Err("At least one recipient pubkey is required".to_string());
    }
    let signer_type = crate::stores::signer::get_signer()
        .ok_or("Failed to get signer: no signer available")?;
    let sender_pk = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get sender pubkey: {}", e))?;
    nostr_client::ensure_relays_ready(&client).await;

    // Resolve each recipient's kind-10050 inbox relays (NIP-17: never broadcast
    // private messages to public write relays).
    let mut recipient_targets: Vec<(PublicKey, Vec<String>)> = Vec::new();
    for &r_pk in &recipient_pks {
        // Never duplicate sender self-wrap: the sender's own copy is always
        // delivered to `own_urls` below (including for note-to-self DMs).
        if r_pk == sender_pk {
            continue;
        }
        let urls = relay_urls(&recipient_inbox_relays(&client, r_pk).await);
        if urls.is_empty() {
            if recipient_pks.len() == 1 {
                return Err(
                    "Recipient has no inbox relays configured (NIP-17 kind 10050). \
                     They may not be able to receive private messages. \
                     Ask them to set up inbox relays in their Nostr client."
                        .to_string(),
                );
            }
            log::warn!(
                "Group DM participant {} has no kind-10050 inbox relays; skipping delivery to them",
                r_pk.to_hex()
            );
            continue;
        }
        recipient_targets.push((r_pk, urls));
    }
    let is_self_dm = recipient_pks.iter().all(|pk| *pk == sender_pk);
    if !is_self_dm && recipient_targets.is_empty() {
        return Err(
            "No recipients have NIP-17 inbox relays configured (kind 10050).".to_string(),
        );
    }

    let own_urls = own_inbox_relay_urls(&client).await;
    if own_urls.is_empty() {
        return Err(
            "You have no inbox relays configured (NIP-17 kind 10050), so your copy of \
             the message cannot be stored. Set inbox relays in Settings → Relays."
                .to_string(),
        );
    }

    Ok(ResolvedNip17Delivery {
        sender_pk,
        recipient_pks,
        recipient_targets,
        own_urls,
        signer_arc: signer_type.as_nostr_signer(),
    })
}

async fn deliver_nip17_rumor(
    delivery: ResolvedNip17Delivery,
    conversation_key: String,
    rumor: UnsignedEvent,
    display_content: String,
    reply_to: Option<EventId>,
    subject: Option<String>,
    expiration_secs: Option<u64>,
) -> Result<PublishResult, String> {
    let rumor_id = rumor.id;
    let mut unique_relays: Vec<String> = Vec::new();
    for (_, urls) in &delivery.recipient_targets {
        for u in urls {
            if !unique_relays.contains(u) {
                unique_relays.push(u.clone());
            }
        }
    }
    for u in &delivery.own_urls {
        if !unique_relays.contains(u) {
            unique_relays.push(u.clone());
        }
    }
    if let Some(rid) = rumor_id {
        DM_DELIVERY_STATUS.write().insert(
            rid,
            DmDeliveryRecord {
                status: DmDeliveryStatus::Sending,
                relays: unique_relays.clone(),
                conversation_key: conversation_key.clone(),
                content: display_content.clone(),
                reply_to,
                subject: subject.clone(),
                expiration_secs,
                rumor: Some(rumor.clone()),
            },
        );
    }

    let total_wraps = delivery.recipient_targets.len() + 1;
    let mut ok_wraps = 0usize;
    let mut last_err: Option<String> = None;
    let mut first_event_id = String::new();

    for (r_pk, urls) in delivery.recipient_targets {
        match crate::stores::signer::gift_wrap(&*delivery.signer_arc, r_pk, rumor.clone()).await {
            Ok(wrap) => {
                if first_event_id.is_empty() {
                    first_event_id = wrap.id.to_hex();
                }
                match crate::stores::publish_queue::enqueue_targeted(
                    wrap,
                    crate::stores::publish_queue::types::QueueEventType::DirectMessage,
                    urls,
                    std::collections::HashMap::new(),
                )
                .await
                {
                    Ok(_) => ok_wraps += 1,
                    Err(e) => {
                        last_err = Some(format!(
                            "Could not queue the message for recipient {}: {e}",
                            r_pk.to_hex()
                        ));
                    }
                }
            }
            Err(e) => {
                last_err = Some(format!("Failed to create receiver gift wrap: {e}"));
            }
        }
    }

    // Sender's own copy -> sender's kind-10050 inbox relays.
    let sender_gift_wrap =
        match crate::stores::signer::gift_wrap(&*delivery.signer_arc, delivery.sender_pk, rumor.clone()).await {
            Ok(wrap) => Some(wrap),
            Err(e) => {
                last_err = Some(format!("Failed to create sender gift wrap: {e}"));
                None
            }
        };
    let optimistic = sender_gift_wrap.as_ref().and_then(|wrap| {
        build_sent_dm_multi(
            &rumor,
            wrap.clone(),
            delivery.sender_pk,
            &delivery.recipient_pks,
        )
    });
    if let Some(wrap) = sender_gift_wrap {
        match crate::stores::publish_queue::enqueue_targeted(
            wrap,
            crate::stores::publish_queue::types::QueueEventType::DirectMessage,
            delivery.own_urls,
            std::collections::HashMap::new(),
        )
        .await
        {
            Ok(_) => ok_wraps += 1,
            Err(e) => {
                last_err = Some(format!("Could not queue your copy of the message: {e}"));
            }
        }
    }

    let final_status = if ok_wraps == total_wraps {
        DmDeliveryStatus::Sent {
            relay_count: unique_relays.len(),
        }
    } else if ok_wraps > 0 {
        DmDeliveryStatus::Partial {
            ok: ok_wraps,
            total: total_wraps,
        }
    } else {
        DmDeliveryStatus::Failed(
            last_err
                .clone()
                .unwrap_or_else(|| "Failed to queue encrypted DM".to_string()),
        )
    };
    if let Some(rid) = rumor_id
        && let Some(rec) = DM_DELIVERY_STATUS.write().get_mut(&rid) {
            rec.status = final_status.clone();
        }

    match optimistic {
        Some((message, key)) => {
            let participants: Vec<String> = delivery
                .recipient_pks
                .iter()
                .map(|p| p.to_hex())
                .collect();
            upsert_message_with_meta(message.clone(), key.clone(), participants, subject);
            upsert_decrypted(key, message, display_content);
        }
        None if ok_wraps > 0 => {
            if let Err(e) = init_dms().await {
                log::error!(
                    "Failed to refresh DM conversations after sending message: {}",
                    e
                );
            }
        }
        None => {}
    }

    if ok_wraps == 0 {
        return Err(last_err.unwrap_or_else(|| "Failed to send DM".to_string()));
    }
    log::info!(
        "NIP-17 DM enqueued ({ok_wraps}/{total_wraps} wraps): {}",
        first_event_id
    );
    Ok(PublishResult {
        event_id: first_event_id,
        queue_id: None,
        queued: true,
        successful_relays: unique_relays,
        failed_relays: vec![],
        event: None,
    })
}

/// Full-featured NIP-17 send supporting multi-participant group fan-out,
/// reply-to `e` tag, and optional group `subject`.
pub async fn send_dm_with_options(
    conversation_key: String,
    content: String,
    reply_to: Option<EventId>,
    subject: Option<String>,
) -> Result<PublishResult, String> {
    send_dm_full(conversation_key, content, reply_to, subject, None).await
}

/// Full-featured NIP-17 send with optional NIP-40 disappearing-message
/// `expiration_secs` TTL.
pub async fn send_dm_full(
    conversation_key: String,
    content: String,
    reply_to: Option<EventId>,
    subject: Option<String>,
    expiration_secs: Option<u64>,
) -> Result<PublishResult, String> {
    let delivery = resolve_nip17_delivery(&conversation_key).await?;
    log::info!(
        "Sending NIP-17 DM from {} to {} recipient(s)",
        delivery.sender_pk.to_hex(),
        delivery.recipient_pks.len()
    );
    let rumor = build_nip17_rumor_with_expiration(
        delivery.sender_pk,
        &delivery.recipient_pks,
        content.clone(),
        reply_to,
        subject.as_deref(),
        expiration_secs,
    );
    deliver_nip17_rumor(
        delivery,
        conversation_key,
        rumor,
        content,
        reply_to,
        subject,
        expiration_secs,
    )
    .await
}

/// Retry sending a previously failed or partial outgoing DM rumor, preserving
/// original rumor kind & tags (including NIP-17 kind-15 encrypted media).
pub async fn retry_dm(rumor_id: EventId) -> Result<PublishResult, String> {
    let rec = DM_DELIVERY_STATUS
        .peek()
        .get(&rumor_id)
        .cloned()
        .ok_or_else(|| "Original message delivery record not found".to_string())?;
    if let Some(saved_rumor) = rec.rumor {
        let delivery = resolve_nip17_delivery(&rec.conversation_key).await?;
        return deliver_nip17_rumor(
            delivery,
            rec.conversation_key,
            saved_rumor,
            rec.content,
            rec.reply_to,
            rec.subject,
            rec.expiration_secs,
        )
        .await;
    }
    send_dm_full(
        rec.conversation_key,
        rec.content,
        rec.reply_to,
        rec.subject,
        rec.expiration_secs,
    )
    .await
}

/// Update a NIP-17 group DM's NIP-14 `subject` locally and broadcast a short
/// subject-change message carrying the updated `["subject", ...]` tag so all
/// participants adopt the new group title.
pub async fn update_group_subject(
    conversation_key: String,
    new_subject: String,
) -> Result<(), String> {
    let trimmed = new_subject.trim().to_string();
    if trimmed.is_empty() {
        return Err("Group subject cannot be empty".to_string());
    }
    if let Some(convo) = CONVERSATIONS.resolve().data().write().get_mut(&conversation_key) {
        convo.subject = Some(trimmed.clone());
    }
    send_dm_full(
        conversation_key,
        format!("Updated group name to \"{trimmed}\""),
        None,
        Some(trimmed),
        None,
    )
    .await?;
    Ok(())
}

/// Encrypt a file locally with AES-256-GCM (NIP-17 `kind 15`), upload ONLY the
/// ciphertext to the user's Blossom server (failing fast on error — never
/// falling back to unencrypted upload), and gift-wrap the `kind 15` rumor to
/// each recipient's `kind 10050` inbox relays plus a self copy.
pub async fn send_dm_media(
    conversation_key: String,
    bytes: Vec<u8>,
    filename: String,
    mime_type: String,
    reply_to: Option<EventId>,
    subject: Option<String>,
) -> Result<PublishResult, String> {
    use nostr::event::{EventBuilder, FinalizeUnsignedEvent, Tag};
    if bytes.is_empty() {
        return Err("Cannot send an empty attachment".to_string());
    }
    if bytes.len() > nostrblue_marmot::marmot_media::MAX_ENCRYPTED_MEDIA_BYTES {
        return Err("Attachment exceeds the 25 MiB limit".to_string());
    }
    let clean_mime = if mime_type.trim().is_empty() {
        "application/octet-stream".to_string()
    } else {
        mime_type.trim().to_ascii_lowercase()
    };

    // Resolve kind-10050 inbox relays BEFORE uploading ciphertext to Blossom.
    let delivery = resolve_nip17_delivery(&conversation_key).await?;

    // Strip EXIF/container metadata and compute placeholders before encrypting.
    let cleaned = nostrblue_protocol::media_strip::strip_media_metadata(&bytes, &clean_mime);
    let (dim, blurhash, thumbhash) =
        crate::stores::blossom_store::extract_image_placeholder_meta(&cleaned, &clean_mime);

    let encrypted = nostrblue_protocol::nip17_media::encrypt_nip17_file(&cleaned)?;
    let uploaded_url =
        crate::stores::blossom_store::upload_encrypted_blob(encrypted.ciphertext.clone(), None)
            .await
            .map_err(|e| format!("Encrypted attachment upload failed (not sent unencrypted): {e}"))?;

    let mut tags: Vec<Tag> = delivery
        .recipient_pks
        .iter()
        .map(|pk| Tag::public_key(*pk))
        .collect();
    if let Some(reply_id) = reply_to {
        tags.push(Tag::event(reply_id));
    }
    if let Some(subj) = subject.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("subject", [subj.to_string()]));
    }
    tags.extend(
        nostrblue_protocol::nip17_media::build_nip17_file_tags_with_thumbhash(
            &clean_mime,
            &encrypted,
            dim.as_deref(),
            blurhash.as_deref(),
            thumbhash.as_deref(),
        ),
    );

    let mut rumor = EventBuilder::new(
        Kind::Custom(nostrblue_protocol::nip17_media::KIND_ENCRYPTED_FILE_MESSAGE),
        uploaded_url,
    )
    .tags(tags)
    .finalize_unsigned(delivery.sender_pk);
    rumor.ensure_id();

    let preview = if filename.trim().is_empty() {
        format!("[Encrypted {clean_mime}]")
    } else {
        format!("[Encrypted {clean_mime}: {}]", filename.trim())
    };
    deliver_nip17_rumor(
        delivery,
        conversation_key,
        rumor,
        preview,
        reply_to,
        subject,
        None,
    )
    .await
}

/// Send a gift-wrapped private NIP-17 reaction (kind 7 rumor) to a DM message.
pub async fn send_dm_reaction(
    conversation_key: String,
    target_rumor_id: EventId,
    emoji: String,
) -> Result<(), String> {
    use nostr::event::{EventBuilder, FinalizeUnsignedEvent, Tag};
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let signer_type = crate::stores::signer::get_signer()
        .ok_or("Failed to get signer: no signer available")?;
    let sender_pk = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get sender pubkey: {}", e))?;
    let recipient_pks: Vec<PublicKey> = conversation_key
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| PublicKey::parse(s).ok())
        .collect();
    if recipient_pks.is_empty() {
        return Err("No valid recipients for DM reaction".to_string());
    }
    let mut tags: Vec<Tag> = recipient_pks.iter().map(|pk| Tag::public_key(*pk)).collect();
    tags.push(Tag::event(target_rumor_id));
    let mut rumor = EventBuilder::new(Kind::Reaction, emoji.clone())
        .tags(tags)
        .finalize_unsigned(sender_pk);
    rumor.ensure_id();

    let signer_arc = signer_type.as_nostr_signer();
    for &r_pk in &recipient_pks {
        let urls = relay_urls(&recipient_inbox_relays(&client, r_pk).await);
        if urls.is_empty() {
            continue;
        }
        if let Ok(wrap) = crate::stores::signer::gift_wrap(&*signer_arc, r_pk, rumor.clone()).await {
            let _ = crate::stores::publish_queue::enqueue_targeted(
                wrap,
                crate::stores::publish_queue::types::QueueEventType::DirectMessage,
                urls,
                std::collections::HashMap::new(),
            )
            .await;
        }
    }
    let own_urls = own_inbox_relay_urls(&client).await;
    if !own_urls.is_empty()
        && let Ok(wrap) =
            crate::stores::signer::gift_wrap(&*signer_arc, sender_pk, rumor).await
        {
            let _ = crate::stores::publish_queue::enqueue_targeted(
                wrap,
                crate::stores::publish_queue::types::QueueEventType::DirectMessage,
                own_urls,
                std::collections::HashMap::new(),
            )
            .await;
        }
    let participants: Vec<String> = recipient_pks.iter().map(|p| p.to_hex()).collect();
    upsert_dm_reaction(
        conversation_key,
        participants,
        target_rumor_id,
        sender_pk,
        emoji,
        crate::platform::timestamp::now_secs(),
    );
    Ok(())
}

/// Download and AES-256-GCM decrypt a NIP-17 kind-15 encrypted media attachment,
/// enforcing a 25 MiB streaming download cap and strict MIME allowlist (excluding
/// active `image/svg+xml`) before returning a `data:<mime>;base64,...` URI.
pub async fn fetch_and_decrypt_nip17_media(
    attachment: &nostrblue_protocol::nip17_media::Nip17FileAttachment,
) -> Result<String, String> {
    use base64::engine::general_purpose::STANDARD as BASE64_STD;
    use base64::Engine;
    if !nostrblue_protocol::validation::is_public_media_url(&attachment.url) {
        return Err("Encrypted attachment URL is not a valid public HTTPS URL".to_string());
    }
    let resp = crate::platform::http::http_client()
        .map_err(|e| format!("HTTP client error: {e}"))?
        .get(&attachment.url)
        .send()
        .await
        .map_err(|e| format!("Failed to download encrypted media: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Attachment server returned HTTP {}", resp.status()));
    }
    let max_bytes = nostrblue_marmot::marmot_media::MAX_ENCRYPTED_MEDIA_BYTES;
    let ciphertext = crate::platform::http::read_response_bytes_bounded(resp, max_bytes).await?;
    let plaintext = nostrblue_protocol::nip17_media::decrypt_nip17_file(&ciphertext, attachment)?;
    let safe_mime =
        crate::stores::social::marmot_store::sanitize_encrypted_media_mime(&attachment.file_type);
    Ok(format!("data:{};base64,{}", safe_mime, BASE64_STD.encode(&plaintext)))
}

/// Return hex pubkeys of recipients in `conversation_key` who have not
/// published NIP-17 kind-`10050` DM inbox relays.
pub async fn check_recipients_missing_inbox_relays(conversation_key: &str) -> Vec<String> {
    let Some(client) = nostr_client::NOSTR_CLIENT.read().as_ref().cloned() else {
        return Vec::new();
    };
    let sender_hex = nostr_client::get_cached_pubkey()
        .ok()
        .map(|p| p.to_hex());
    let mut missing = Vec::new();
    let tokens: Vec<PublicKey> = conversation_key
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .filter_map(|s| PublicKey::parse(s).ok())
        .collect();
    for pk in &tokens {
        let hex = pk.to_hex();
        if tokens.len() > 1 && sender_hex.as_deref() == Some(hex.as_str()) {
            continue;
        }
        if recipient_inbox_relays(&client, *pk).await.is_empty() {
            missing.push(hex);
        }
    }
    missing
}

/// Send an encrypted DM using a temporary generated key instead of the current
/// app signer. This is useful for one-off contact/reporting flows that should
/// work even when the user is not signed in.
pub async fn send_dm_with_temporary_keys(
    recipient_pubkey: String,
    content: String,
) -> Result<PublishResult, String> {
    use nostr::key::Keys;

    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    let recipient_pk = PublicKey::parse(&recipient_pubkey)
        .map_err(|e| format!("Invalid recipient pubkey: {}", e))?;

    nostr_client::ensure_relays_ready(&client).await;
    let receiver_urls = relay_urls(&recipient_inbox_relays(&client, recipient_pk).await);
    if receiver_urls.is_empty() {
        return Err(
            "Recipient has no inbox relays configured (NIP-17 kind 10050). \
                   They may not be able to receive private messages."
                .to_string(),
        );
    }

    let temp_keys = Keys::generate();
    let sender_pk = temp_keys.public_key();
    log::info!(
        "Sending DM from temporary key {} to {}",
        sender_pk.to_hex(),
        recipient_pubkey
    );

    let rumor = build_nip17_rumor(sender_pk, &[recipient_pk], content, None, None);
    let receiver_gift_wrap = {
                use nostr::event::FinalizeEvent;
                use nostr::nips::nip59::GiftWrapBuilder;
        GiftWrapBuilder::new(recipient_pk, rumor)
            .finalize(&temp_keys)
            .map_err(|e| format!("Failed to create receiver gift wrap: {}", e))?
    };

    let receiver_event_id = receiver_gift_wrap.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        receiver_gift_wrap,
        crate::stores::publish_queue::types::QueueEventType::DirectMessage,
        receiver_urls,
        std::collections::HashMap::new(),
    )
    .await
    .map_err(|e| format!("Could not queue the message: {e}"))?;
    log::info!("Temporary-key DM enqueued to inbox relays: {}", receiver_event_id);
    Ok(PublishResult {
        event_id: receiver_event_id,
        queue_id: None,
        queued: true,
        successful_relays: vec![],
        failed_relays: vec![],
        event: None,
    })
}
/// Decrypt a DM message (supports NIP-04 and NIP-17)
/// NIP-04 results are cached to avoid repeated signer popup spam.
pub async fn decrypt_dm(msg: &ConversationMessage) -> Result<String, NostrBlueError> {
    if let ConversationMessage::Nip17 { rumor, .. } = msg {
        if rumor.kind.as_u16() == nostrblue_protocol::nip17_media::KIND_ENCRYPTED_FILE_MESSAGE
            && let Some(meta) = msg.encrypted_file_attachment() {
                return Ok(format!("[Encrypted attachment: {}]", meta.file_type));
            }
        log::debug!("Returning NIP-17 message content from rumor");
        return Ok(rumor.content.clone());
    }
    let ConversationMessage::Nip04 { event } = msg else {
        return Err(NostrBlueError::Other("Invalid message type".to_string()));
    };
    if event.kind != Kind::EncryptedDirectMessage {
        return Err(NostrBlueError::Other(format!(
            "Unsupported message kind: {:?}",
            event.kind
        )));
    }
    // NIP-04 content always carries an IV. Without one this is not an
    // encrypted message at all — anyone can author a kind-4 event with
    // arbitrary plaintext, and returning it here rendered that plaintext as
    // if it were a decrypted private message from the sender.
    if !event.content.contains("?iv=") {
        return Err(NostrBlueError::Other(
            "Message is not encrypted (missing IV) and was not displayed".to_string(),
        ));
    }
    // Check decrypt cache first (scoped per signed-in account pubkey)
    let cache_key = (active_cache_owner(), event.id);
    {
        let mut cache = get_decrypt_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.get(&cache_key) {
            match cached {
                DecryptResult::Success(content) => return Ok(content.clone()),
                DecryptResult::RetryableFailure(failed_at) => {
                    if failed_at.elapsed().as_secs() < RETRY_COOLDOWN_SECS {
                        return Err(NostrBlueError::Other(
                            "Decryption failed, retrying soon".to_string(),
                        ));
                    }
                    // Cooldown expired, fall through to retry
                }
            }
        }
    }
    let my_pubkey = auth_store::get_pubkey().ok_or(NostrBlueError::NotAuthenticated)?;
    let other_pubkey = if event.pubkey.to_string() == my_pubkey {
        event
            .tags
            .iter()
            .find(|tag| tag.kind() == "p")
            .and_then(|tag| tag.content())
            .ok_or(NostrBlueError::Other(
                "No recipient found in sent message".to_string(),
            ))?
            .to_string()
    } else {
        event.pubkey.to_string()
    };
    let other_pk = PublicKey::parse(&other_pubkey)?;
    let signer = match crate::stores::signer::get_signer() {
        Some(s) => s.as_nostr_signer(),
        None => return Err(NostrBlueError::SignerNotAvailable),
    };
    match signer.nip04_decrypt(&other_pk, &event.content).await {
        Ok(decrypted) => {
            log::debug!("Successfully decrypted NIP-04 message");
            let mut cache = get_decrypt_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache.put(cache_key, DecryptResult::Success(decrypted.clone()));
            Ok(decrypted)
        }
        Err(e) => {
            log::error!("Failed to decrypt NIP-04 message: {}", e);
            let mut cache = get_decrypt_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache.put(cache_key, DecryptResult::RetryableFailure(Instant::now()));
            Err(NostrBlueError::Other(format!(
                "Failed to decrypt NIP-04 message: {}",
                e
            )))
        }
    }
}
/// Get a specific conversation (filtering out any newly expired NIP-40 messages)
pub fn get_conversation(pubkey: &str) -> Option<Conversation> {
    let mut convo = CONVERSATIONS.resolve().data().read().get(pubkey).cloned()?;
    convo.messages.retain(|m| !m.is_expired());
    Some(convo)
}
/// Get all conversations sorted by last message time (filtering out expired NIP-40 messages)
pub fn get_conversations_sorted() -> Vec<Conversation> {
    let mut convos: Vec<Conversation> = CONVERSATIONS
        .resolve()
        .data()
        .read()
        .values()
        .cloned()
        .map(|mut c| {
            c.messages.retain(|m| !m.is_expired());
            c
        })
        .collect();
    convos.sort_by(|a, b| {
        let last_a = a
            .messages
            .last()
            .map(|m| m.created_at())
            .unwrap_or_default();
        let last_b = b
            .messages
            .last()
            .map(|m| m.created_at())
            .unwrap_or_default();
        last_b.cmp(&last_a)
    });
    convos
}

#[cfg(test)]
mod upsert_tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    /// Run `f` with a Dioxus runtime and inside a scope: `GlobalSignal`
    /// access needs the runtime, and the tracked `Store` write inside
    /// `upsert_message` needs a current scope to subscribe.
    fn with_root_scope(f: impl FnOnce()) {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(dioxus_core::ScopeId::ROOT, f);
    }

    fn nip04_message() -> ConversationMessage {
        let keys = nostr::key::Keys::generate();
        let event = nostr::event::EventBuilder::new(nostr::event::Kind::EncryptedDirectMessage, "?iv=AA==")
            .finalize(&keys)
            .unwrap();
        ConversationMessage::Nip04 { event }
    }

    #[test]
    fn live_upserted_conversation_carries_the_partner_pubkey() {
        with_root_scope(|| {
            CONVERSATIONS.resolve().data().write().clear();

            let partner = "63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a";
            upsert_message(nip04_message(), partner.to_string());

            let store = CONVERSATIONS.resolve();
            let conversations = store.data();
            let data = conversations.read();
            let convo = data.get(partner).expect("conversation inserted");
            assert_eq!(convo.pubkey, partner);
            assert_eq!(convo.messages.len(), 1);

            drop(data);
            CONVERSATIONS.resolve().data().write().clear();
        });
    }

    #[test]
    fn upsert_deduplicates_by_event_id() {
        with_root_scope(|| {
            CONVERSATIONS.resolve().data().write().clear();

            let partner = "63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a".to_string();
            let msg = nip04_message();
            upsert_message(msg.clone(), partner.clone());
            upsert_message(msg, partner.clone());

            let store = CONVERSATIONS.resolve();
            let conversations = store.data();
            assert_eq!(conversations.read().get(&partner).unwrap().messages.len(), 1);

            CONVERSATIONS.resolve().data().write().clear();
        });
    }
}

#[cfg(test)]
mod inbox_and_id_tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, FinalizeUnsignedEvent, Tag};
    use nostr::key::Keys;

    fn inbox_event(relay: &str) -> Event {
        let keys = Keys::generate();
        EventBuilder::new(Kind::InboxRelays, "")
            .tags(vec![Tag::parse(["relay", relay]).unwrap()])
            .finalize(&keys)
            .unwrap()
    }

    #[test]
    fn inbox_relays_come_from_the_newest_list() {
        let keys = Keys::generate();
        let old = EventBuilder::new(Kind::InboxRelays, "")
            .tags(vec![Tag::parse(["relay", "wss://old.example"]).unwrap()])
            .custom_created_at(Timestamp::from(1_700_000_000))
            .finalize(&keys)
            .unwrap();
        let new = inbox_event("wss://new.example");
        let relays = inbox_relays_from(vec![old, new]);
        assert_eq!(relays.len(), 1);
        assert_eq!(relays[0].as_str(), "wss://new.example");
        assert!(inbox_relays_from(Vec::new()).is_empty());
    }

    #[test]
    fn nip17_messages_are_identified_by_their_rumor() {
        let keys = Keys::generate();
        let recipient = Keys::generate().public_key();
        let mut rumor = EventBuilder::new(Kind::PrivateDirectMessage, "hello")
            .finalize_unsigned(keys.public_key());
        rumor.ensure_id();
        // The wrap is an opaque encrypted container; any signed kind-1059
        // event stands in for it here.
        let wrap = EventBuilder::new(Kind::GiftWrap, "?")
            .finalize(&Keys::generate())
            .unwrap();
        let _ = recipient;
        let message = ConversationMessage::Nip17 {
            gift_wrap: wrap,
            rumor,
            sender: keys.public_key(),
        };
        // The wrap is sealed by an ephemeral key and differs per copy; the
        // rumor id is what both copies share.
        assert_ne!(message.id(), match &message {
            ConversationMessage::Nip17 { gift_wrap, .. } => gift_wrap.id,
            _ => unreachable!(),
        });
    }

    #[test]
    fn dm_fetch_since_widens_by_the_randomization_window() {
        assert_eq!(dm_fetch_since(Timestamp::from(0)).as_secs(), 0);
        assert_eq!(
            dm_fetch_since(Timestamp::from(2_000_000_000)).as_secs(),
            2_000_000_000 - 48 * 60 * 60
        );
        // Never before the epoch.
        assert_eq!(dm_fetch_since(Timestamp::from(60)).as_secs(), 0);
    }

    /// The optimistic entry `send_dm` appends is keyed by the rumor id —
    /// what our own relayed copy unwraps to — so the live dedup collapses
    /// the two, and it lands under the recipient's conversation exactly as
    /// `upsert_raw_event` would place the relayed copy.
    #[test]
    fn sent_dm_builds_an_optimistic_entry_in_the_relayed_shape() {
        let sender = Keys::generate();
        let recipient = Keys::generate();
        let mut rumor = EventBuilder::new(Kind::PrivateDirectMessage, "hello")
            .tags([Tag::public_key(recipient.public_key())])
            .finalize_unsigned(sender.public_key());
        rumor.ensure_id();
        // The wrap is an opaque encrypted container; any signed kind-1059
        // event stands in for it here.
        let wrap = EventBuilder::new(Kind::GiftWrap, "?")
            .finalize(&Keys::generate())
            .unwrap();

        let (message, partner) = build_sent_dm(
            &rumor,
            wrap.clone(),
            sender.public_key(),
            recipient.public_key(),
        )
        .expect("a sent kind-14 rumor builds an optimistic entry");
        assert_eq!(partner, recipient.public_key().to_string());
        assert_eq!(message.id(), rumor.id.expect("id ensured"));
        assert_eq!(message.sender(), sender.public_key());
        assert_eq!(
            match &message {
                ConversationMessage::Nip17 { rumor, .. } => rumor.content.clone(),
                _ => unreachable!("built as NIP-17"),
            },
            "hello"
        );

        // Pieces that do not describe a DM to `recipient` are refused, so
        // the caller falls back to the refetch.
        let someone_else = Keys::generate().public_key();
        assert!(build_sent_dm(&rumor, wrap.clone(), sender.public_key(), someone_else).is_none());
        assert!(build_sent_dm(&rumor, wrap.clone(), someone_else, recipient.public_key()).is_none());
        let mut not_a_dm = EventBuilder::new(Kind::TextNote, "hi")
            .tags([Tag::public_key(recipient.public_key())])
            .finalize_unsigned(sender.public_key());
        not_a_dm.ensure_id();
        assert!(
            build_sent_dm(&not_a_dm, wrap, sender.public_key(), recipient.public_key()).is_none()
        );
    }

    #[test]
    fn nip17_rejects_rumors_excluding_current_user_and_keys_group_dms_canonically() {
        let me = Keys::generate();
        let alice = Keys::generate();
        let bob = Keys::generate();
        let mallory = Keys::generate();

        // Spoofed rumor where `me` is neither sender nor in `p` tags must be rejected.
        let spoofed = build_nip17_rumor(
            mallory.public_key(),
            &[alice.public_key()],
            "spoofed".to_string(),
            None,
            None,
        );
        assert!(
            classify_nip17_conversation(&spoofed, mallory.public_key(), &me.public_key().to_hex())
                .is_none(),
            "rumor that does not include current user must be rejected"
        );

        // Multi-party group DM from Alice to [Me, Bob] vs from Bob to [Alice, Me]
        // must converge to the exact same canonical conversation key.
        let from_alice = build_nip17_rumor(
            alice.public_key(),
            &[me.public_key(), bob.public_key()],
            "group hi".to_string(),
            None,
            Some("Rust Devs"),
        );
        let from_bob = build_nip17_rumor(
            bob.public_key(),
            &[alice.public_key(), me.public_key()],
            "group reply".to_string(),
            None,
            None,
        );
        let (key_a, peers_a, subj_a) =
            classify_nip17_conversation(&from_alice, alice.public_key(), &me.public_key().to_hex())
                .expect("alice group msg");
        let (key_b, peers_b, _) =
            classify_nip17_conversation(&from_bob, bob.public_key(), &me.public_key().to_hex())
                .expect("bob group msg");
        assert_eq!(key_a, key_b);
        assert_eq!(peers_a, peers_b);
        assert_eq!(peers_a.len(), 2);
        assert_eq!(subj_a.as_deref(), Some("Rust Devs"));

        // Private NIP-17 rumors must NEVER carry NIP-89 `client` fingerprinting tags.
        assert!(
            !from_alice.tags.iter().any(|t| t.kind() == "client"),
            "private NIP-17 rumors must not emit client tags"
        );
    }

    #[test]
    fn canonical_conversation_key_normalizes_npub_hex_and_groups() {
        use nostr::nips::nip19::ToBech32;
        let me = Keys::generate();
        let alice = Keys::generate();
        let bob = Keys::generate();

        let (k1, peers1) = canonical_conversation_key(
            &alice.public_key().to_bech32().unwrap(),
            Some(&me.public_key().to_hex()),
        )
        .expect("single npub");
        assert_eq!(k1, alice.public_key().to_hex());
        assert_eq!(peers1, vec![alice.public_key().to_hex()]);

        // Multi-recipient with self included and different input order must match
        let raw_ab = format!(
            "{}, {}, {}",
            bob.public_key().to_bech32().unwrap(),
            me.public_key().to_hex(),
            alice.public_key().to_hex().to_uppercase(),
        );
        let raw_ba = format!(
            "{},{}",
            alice.public_key().to_hex(),
            bob.public_key().to_hex(),
        );
        let (k_ab, p_ab) =
            canonical_conversation_key(&raw_ab, Some(&me.public_key().to_hex())).unwrap();
        let (k_ba, p_ba) =
            canonical_conversation_key(&raw_ba, Some(&me.public_key().to_hex())).unwrap();
        assert_eq!(k_ab, k_ba);
        assert_eq!(p_ab, p_ba);
        assert_eq!(p_ab.len(), 2);

        // Note-to-self keeps own pubkey
        let (k_self, p_self) = canonical_conversation_key(
            &me.public_key().to_bech32().unwrap(),
            Some(&me.public_key().to_hex()),
        )
        .unwrap();
        assert_eq!(k_self, me.public_key().to_hex());
        assert_eq!(p_self, vec![me.public_key().to_hex()]);
    }

    #[test]
    fn unread_count_excludes_own_messages_and_respects_last_read() {
        let me = Keys::generate();
        let bob = Keys::generate();

        let make_msg = |sender: &Keys, ts: u64| {
            let mut rumor = EventBuilder::new(Kind::PrivateDirectMessage, "hi")
                .custom_created_at(Timestamp::from(ts))
                .finalize_unsigned(sender.public_key());
            rumor.ensure_id();
            let wrap = EventBuilder::new(Kind::GiftWrap, "x")
                .finalize(&Keys::generate())
                .unwrap();
            ConversationMessage::Nip17 {
                gift_wrap: wrap,
                rumor,
                sender: sender.public_key(),
            }
        };

        let msgs = vec![
            make_msg(&bob, 100),
            make_msg(&me, 150),
            make_msg(&bob, 200),
            make_msg(&bob, 300),
        ];
        assert_eq!(
            compute_unread_for_messages(&msgs, &me.public_key().to_hex(), 0),
            3
        );
        assert_eq!(
            compute_unread_for_messages(&msgs, &me.public_key().to_hex(), 150),
            2
        );
        assert_eq!(
            compute_unread_for_messages(&msgs, &me.public_key().to_hex(), 300),
            0
        );
    }
}
