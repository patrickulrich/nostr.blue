use crate::error::NostrBlueError;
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

/// Cached decryption result for NIP-04 messages
enum DecryptResult {
    Success(String),
    RetryableFailure(Instant),
}

static DECRYPT_CACHE: OnceLock<Mutex<LruCache<EventId, DecryptResult>>> = OnceLock::new();

fn get_decrypt_cache() -> &'static Mutex<LruCache<EventId, DecryptResult>> {
    DECRYPT_CACHE.get_or_init(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(MAX_DECRYPT_CACHE_SIZE).unwrap(),
        ))
    })
}

const RETRY_COOLDOWN_SECS: u64 = 10;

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

/// The recipient's DM inbox relays (NIP-17 kind 10050), newest list first
/// from the local database, then the general pool, then the indexers — the
/// only path that reaches DISCOVERY-only relays. Empty when the recipient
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
        .query(filter.clone())
        .await
        .unwrap_or_default();
    let cached = inbox_relays_from(cached_events);
    if !cached.is_empty() {
        return cached;
    }

    match nostr_client::fetch_with_client(
        client,
        nostr_client::FetchTarget::Auto(vec![filter.clone()]),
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
    }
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

/// Clear DM caches (called on logout/account switch)
pub fn clear_caches() {
    CONVERSATIONS.read().data().write().clear();
    DECRYPTED_BY_PARTNER.read().data().write().clear();
    *LAST_DM_SYNC.read().data().write() = Timestamp::from(0);
    get_decrypt_cache()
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
    pub messages: Vec<ConversationMessage>,
    /// Gift-wrapped NIP-17 kind-7 reactions keyed by target rumor `EventId`.
    pub reactions: HashMap<EventId, Vec<(PublicKey, String)>>,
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
            messages: Vec::new(),
            reactions: HashMap::new(),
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
pub static CONVERSATIONS: GlobalSignal<Store<ConversationsStore>> =
    Signal::global(|| Store::new(ConversationsStore::default()));

/// Store of decrypted messages per conversation partner pubkey.
/// Used by `ConversationView` to read its visible messages and updated
/// by the streaming subscription callback when new messages arrive.
#[derive(Clone, Debug, PartialEq, Default, Store)]
pub struct DecryptedByPartnerStore {
    pub data: HashMap<String, Vec<(ConversationMessage, String)>>,
}

/// Global store of decrypted messages indexed by partner pubkey.
pub static DECRYPTED_BY_PARTNER: GlobalSignal<Store<DecryptedByPartnerStore>> =
    Signal::global(|| Store::new(DecryptedByPartnerStore::default()));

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
pub static LAST_DM_SYNC: GlobalSignal<Store<LastDmSyncStore>> =
    Signal::global(|| Store::new(LastDmSyncStore::default()));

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
        if let Some(p) = rumor_p_tag {
            if !p.is_empty() {
                return Some(p.to_string());
            }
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
        Some(event.pubkey.to_string())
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
        if tag.kind() == "p" {
            if let Some(raw) = tag.content() {
                if let Ok(pk) = PublicKey::parse(raw) {
                    let h = pk.to_hex();
                    if !all_p_hex.contains(&h) {
                        all_p_hex.push(h);
                    }
                }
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
    let mut conversations = CONVERSATIONS.read().data();
    let mut store = conversations.write();
    let convo = store
        .entry(conversation_key.clone())
        .or_insert_with(|| Conversation::new_for_key(conversation_key.clone(), participants, subject.clone()));
    if subject.is_some() {
        convo.subject = subject;
    }
    if convo.messages.iter().any(|m| m.id() == msg.id()) {
        return; // dedup by event/rumor id
    }
    convo.messages.push(msg);
    convo.messages.sort_by_key(|m| m.created_at());
}

fn upsert_dm_reaction(
    conversation_key: String,
    participants: Vec<String>,
    target_id: EventId,
    sender: PublicKey,
    content: String,
) {
    let mut conversations = CONVERSATIONS.read().data();
    let mut store = conversations.write();
    let convo = store
        .entry(conversation_key.clone())
        .or_insert_with(|| Conversation::new_for_key(conversation_key, participants, None));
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
        let unwrapped = crate::stores::signer::unwrap_gift_wrap(&*signer, &event)
            .await
            .map_err(|e| format!("unwrap_gift_wrap: {}", e))?;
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
                upsert_dm_reaction(convo_key, participants, target_id, unwrapped.sender, emoji);
            }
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
        let partner = determine_partner_pubkey(&event, our_pubkey, None)
            .ok_or_else(|| "Could not determine partner pubkey".to_string())?;
        let msg = ConversationMessage::Nip04 { event };
        upsert_message(msg.clone(), partner.clone());
        Ok(Some((partner, msg)))
    } else {
        Ok(None)
    }
}

/// Append a decrypted message to `DECRYPTED_BY_PARTNER[partner]`.
/// Dedups by event id and keeps the list sorted by timestamp.
pub fn upsert_decrypted(partner: String, msg: ConversationMessage, content: String) {
    let mut decrypted = DECRYPTED_BY_PARTNER.read().data();
    let mut store = decrypted.write();
    let list = store.entry(partner).or_default();
    if list.iter().any(|(m, _)| m.id() == msg.id()) {
        return;
    }
    list.push((msg, content));
    list.sort_by_key(|(m, _)| m.created_at());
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
    let dm_relays = relay::specialty::ensure_dm_relays_connected(&client).await;
    if dm_relays.is_empty() {
        CONVERSATIONS.read().data().write().clear();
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
    // before it. The limits below still bound the result.
    let since = dm_fetch_since(*LAST_DM_SYNC.read().data().read());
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
    let gift_signer = crate::stores::signer::get_signer().map(|s| s.as_nostr_signer());
    let mut conversations: HashMap<String, Conversation> = HashMap::new();
    let mut seen_msg_ids: HashMap<String, std::collections::HashSet<EventId>> = HashMap::new();
    for msg in all_messages {
        if msg.kind == Kind::GiftWrap {
            let Some(ref signer) = gift_signer else {
                log::error!("Failed to unwrap gift wrap: no signer available");
                continue;
            };
            match crate::stores::signer::unwrap_gift_wrap(&**signer, &msg).await {
                Ok(unwrapped) => {
                    let Some((convo_key, participants, subject)) =
                        classify_nip17_conversation(&unwrapped.rumor, unwrapped.sender, &pubkey_str)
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
                            let convo = conversations.entry(convo_key.clone()).or_insert_with(|| {
                                Conversation::new_for_key(convo_key.clone(), participants, subject)
                            });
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

                    let is_dm_kind = unwrapped.rumor.kind == Kind::PrivateDirectMessage
                        || unwrapped.rumor.kind.as_u16()
                            == nostrblue_protocol::nip17_media::KIND_ENCRYPTED_FILE_MESSAGE;
                    if !is_dm_kind {
                        continue;
                    }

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
                    if subject.is_some() {
                        convo.subject = subject;
                    }
                    convo.messages.push(conversation_msg);
                }
                Err(e) => {
                    log::error!("Failed to unwrap gift wrap: {}", e);
                    continue;
                }
            }
        } else {
            let other_pubkey = if msg.pubkey.to_string() == pubkey_str {
                msg.tags
                    .iter()
                    .find(|tag| tag.kind() == "p")
                    .and_then(|tag| tag.content())
                    .unwrap_or_default()
                    .to_string()
            } else {
                msg.pubkey.to_string()
            };
            if other_pubkey.is_empty() {
                continue;
            }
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
    for conversation in conversations.values_mut() {
        conversation.messages.sort_by_key(|a| a.created_at());
    }
    log::info!("Organized into {} conversations", conversations.len());
    *CONVERSATIONS.read().data().write() = conversations;
    *LAST_DM_SYNC.read().data().write() = Timestamp::now();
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
/// Build a clean NIP-17 kind-14 rumor without NIP-89 client fingerprinting tags.
pub(crate) fn build_nip17_rumor(
    sender_pk: PublicKey,
    recipients: &[PublicKey],
    content: String,
    reply_to: Option<EventId>,
    subject: Option<&str>,
) -> UnsignedEvent {
    use nostr::event::{EventBuilder, FinalizeUnsignedEvent, Tag};
    let mut tags: Vec<Tag> = recipients.iter().map(|pk| Tag::public_key(*pk)).collect();
    if let Some(reply_id) = reply_to {
        tags.push(Tag::event(reply_id));
    }
    if let Some(subj) = subject.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("subject", [subj.to_string()]));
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
    send_dm_with_options(recipient_pubkey, content, None, subject).await
}

/// Full-featured NIP-17 send supporting multi-participant group fan-out,
/// reply-to `e` tag, and optional group `subject`.
pub async fn send_dm_with_options(
    conversation_key: String,
    content: String,
    reply_to: Option<EventId>,
    subject: Option<String>,
) -> Result<PublishResult, String> {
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
    log::info!(
        "Sending NIP-17 DM from {} to {} recipient(s)",
        sender_pk.to_hex(),
        recipient_pks.len()
    );
    nostr_client::ensure_relays_ready(&client).await;

    // Resolve each recipient's kind-10050 inbox relays (NIP-17: never broadcast
    // private messages to public write relays).
    let mut recipient_targets: Vec<(PublicKey, Vec<String>)> = Vec::new();
    for &r_pk in &recipient_pks {
        if r_pk == sender_pk && recipient_pks.len() > 1 {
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
    if recipient_targets.is_empty() {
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

    let rumor = build_nip17_rumor(
        sender_pk,
        &recipient_pks,
        content.clone(),
        reply_to,
        subject.as_deref(),
    );
    let signer_arc = signer_type.as_nostr_signer();

    // Create and enqueue one individually-encrypted gift wrap per recipient.
    let mut first_event_id = String::new();
    for (r_pk, urls) in recipient_targets {
        let wrap = crate::stores::signer::gift_wrap(&*signer_arc, r_pk, rumor.clone())
            .await
            .map_err(|e| format!("Failed to create receiver gift wrap: {}", e))?;
        if first_event_id.is_empty() {
            first_event_id = wrap.id.to_hex();
        }
        crate::stores::publish_queue::enqueue_targeted(
            wrap,
            crate::stores::publish_queue::types::QueueEventType::DirectMessage,
            urls,
            std::collections::HashMap::new(),
        )
        .await
        .map_err(|e| format!("Could not queue the message for recipient {}: {e}", r_pk.to_hex()))?;
    }

    // Sender's own copy -> sender's kind-10050 inbox relays.
    let sender_gift_wrap =
        crate::stores::signer::gift_wrap(&*signer_arc, sender_pk, rumor.clone())
            .await
            .map_err(|e| format!("Failed to create sender gift wrap: {}", e))?;
    let optimistic = build_sent_dm_multi(
        &rumor,
        sender_gift_wrap.clone(),
        sender_pk,
        &recipient_pks,
    );
    crate::stores::publish_queue::enqueue_targeted(
        sender_gift_wrap,
        crate::stores::publish_queue::types::QueueEventType::DirectMessage,
        own_urls,
        std::collections::HashMap::new(),
    )
    .await
    .map_err(|e| format!("Could not queue your copy of the message: {e}"))?;
    log::info!("NIP-17 DM enqueued to inbox relays: {}", first_event_id);

    match optimistic {
        Some((message, key)) => {
            let participants: Vec<String> = recipient_pks.iter().map(|p| p.to_hex()).collect();
            upsert_message_with_meta(message.clone(), key.clone(), participants, subject);
            upsert_decrypted(key, message, content);
        }
        None => {
            if let Err(e) = init_dms().await {
                log::error!(
                    "Failed to refresh DM conversations after sending message: {}",
                    e
                );
            }
        }
    }
    Ok(PublishResult {
        event_id: first_event_id,
        queue_id: None,
        queued: true,
        successful_relays: vec![],
        failed_relays: vec![],
        event: None,
    })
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
    if !own_urls.is_empty() {
        if let Ok(wrap) =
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
    }
    let participants: Vec<String> = recipient_pks.iter().map(|p| p.to_hex()).collect();
    upsert_dm_reaction(conversation_key, participants, target_rumor_id, sender_pk, emoji);
    Ok(())
}

/// Download and AES-256-GCM decrypt a NIP-17 kind-15 encrypted media attachment,
/// returning a `data:<mime>;base64,...` URI for safe in-memory rendering.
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
    let ciphertext = resp
        .bytes()
        .await
        .map_err(|e| format!("Failed to read encrypted media bytes: {e}"))?;
    let plaintext = nostrblue_protocol::nip17_media::decrypt_nip17_file(&ciphertext, attachment)?;
    let mime = attachment.file_type.trim();
    let safe_mime = if mime.starts_with("image/")
        || mime.starts_with("audio/")
        || mime.starts_with("video/")
    {
        mime
    } else {
        "application/octet-stream"
    };
    Ok(format!("data:{};base64,{}", safe_mime, BASE64_STD.encode(&plaintext)))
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
        if rumor.kind.as_u16() == nostrblue_protocol::nip17_media::KIND_ENCRYPTED_FILE_MESSAGE {
            if let Some(meta) = msg.encrypted_file_attachment() {
                return Ok(format!("[Encrypted attachment: {}]", meta.file_type));
            }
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
    // Check decrypt cache first
    {
        let mut cache = get_decrypt_cache()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(cached) = cache.get(&event.id) {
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
            cache.put(event.id, DecryptResult::Success(decrypted.clone()));
            Ok(decrypted)
        }
        Err(e) => {
            log::error!("Failed to decrypt NIP-04 message: {}", e);
            let mut cache = get_decrypt_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            cache.put(event.id, DecryptResult::RetryableFailure(Instant::now()));
            Err(NostrBlueError::Other(format!(
                "Failed to decrypt NIP-04 message: {}",
                e
            )))
        }
    }
}
/// Get a specific conversation
pub fn get_conversation(pubkey: &str) -> Option<Conversation> {
    CONVERSATIONS.read().data().read().get(pubkey).cloned()
}
/// Get all conversations sorted by last message time
pub fn get_conversations_sorted() -> Vec<Conversation> {
    let mut convos: Vec<Conversation> = CONVERSATIONS
        .read()
        .data()
        .read()
        .values()
        .cloned()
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
            *CONVERSATIONS.write() = Store::new(ConversationsStore::default());

            let partner = "63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a";
            upsert_message(nip04_message(), partner.to_string());

            let store = CONVERSATIONS.read();
            let conversations = store.data();
            let data = conversations.read();
            let convo = data.get(partner).expect("conversation inserted");
            assert_eq!(convo.pubkey, partner);
            assert_eq!(convo.messages.len(), 1);

            drop(data);
            drop(store);
            *CONVERSATIONS.write() = Store::new(ConversationsStore::default());
        });
    }

    #[test]
    fn upsert_deduplicates_by_event_id() {
        with_root_scope(|| {
            *CONVERSATIONS.write() = Store::new(ConversationsStore::default());

            let partner = "63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a".to_string();
            let msg = nip04_message();
            upsert_message(msg.clone(), partner.clone());
            upsert_message(msg, partner.clone());

            let store = CONVERSATIONS.read();
            let conversations = store.data();
            assert_eq!(conversations.read().get(&partner).unwrap().messages.len(), 1);

            drop(store);
            *CONVERSATIONS.write() = Store::new(ConversationsStore::default());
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
}
