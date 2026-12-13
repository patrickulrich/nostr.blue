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
/// falling back to their NIP-65 write relays when they publish no inbox
/// list — the sender's copy of a private message still needs a home.
async fn own_inbox_relay_urls(client: &nostr_sdk::client::Client) -> Vec<String> {
    let Ok(me) = nostr_client::get_cached_pubkey() else {
        return Vec::new();
    };
    let inbox = recipient_inbox_relays(client, me).await;
    if !inbox.is_empty() {
        return relay_urls(&inbox);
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
}
/// Represents a DM conversation with another user
#[derive(Clone, Debug, PartialEq)]
pub struct Conversation {
    pub pubkey: String,
    pub messages: Vec<ConversationMessage>,
    pub unread_count: usize,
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

/// Insert a single message into the right conversation, with dedup
/// and sort. Returns the partner pubkey for downstream use.
pub fn upsert_message(msg: ConversationMessage, partner_pubkey: String) {
    let mut conversations = CONVERSATIONS.read().data();
    let mut store = conversations.write();
    let convo = store
        .entry(partner_pubkey.clone())
        .or_insert_with(|| Conversation {
            // The conversation must carry its partner pubkey: UI and routing
            // read `Conversation::pubkey`, not the map key (a live-created
            // conversation used to be inserted with an empty pubkey).
            pubkey: partner_pubkey.clone(),
            messages: Vec::new(),
            unread_count: 0,
        });
    if convo.messages.iter().any(|m| m.id() == msg.id()) {
        return; // dedup by event id
    }
    convo.messages.push(msg);
    convo.messages.sort_by_key(|m| m.created_at());
}

/// Build the optimistic conversation entry for a DM we just sent, from the
/// pieces `send_dm` already holds: the kind-14 rumor and our own copy of the
/// gift wrap. Returns the message and its conversation partner in the same
/// shape [`upsert_raw_event`] produces when the relays later hand our copy
/// back — both stores dedup by rumor id, so the live copy collapses into
/// this one.
///
/// `None` when the pieces do not describe a DM to `recipient` (rumor is not
/// kind 14, carries no id, is not ours, or its `p` tag is somebody else);
/// the caller then falls back to the full `init_dms` refetch.
fn build_sent_dm(
    rumor: &UnsignedEvent,
    sender_gift_wrap: Event,
    sender: PublicKey,
    recipient: PublicKey,
) -> Option<(ConversationMessage, String)> {
    if rumor.kind != Kind::PrivateDirectMessage || rumor.id.is_none() || rumor.pubkey != sender {
        return None;
    }
    // Same partner derivation as `upsert_raw_event` / `init_dms`: the
    // rumor's `p` tag, verbatim, checked against the intended recipient.
    let p_tag = rumor
        .tags
        .iter()
        .find(|tag| tag.kind() == "p")
        .and_then(|tag| tag.content())?;
    if PublicKey::parse(p_tag).ok() != Some(recipient) {
        return None;
    }
    Some((
        ConversationMessage::Nip17 {
            gift_wrap: sender_gift_wrap,
            rumor: rumor.clone(),
            sender,
        },
        p_tag.to_string(),
    ))
}

/// Classify an event (NIP-04 or NIP-17), unwrap the gift wrap if needed,
/// upsert into `CONVERSATIONS`. Returns the partner pubkey on success
/// (so the caller can route decryption to the active conversation).
pub async fn upsert_raw_event(
    event: Event,
    our_pubkey: &str,
    _client: &nostr_sdk::client::Client,
) -> Result<Option<String>, String> {
    if event.kind == Kind::GiftWrap {
        let signer = crate::stores::signer::get_signer()
            .ok_or("No signer available")?
            .as_nostr_signer();
        let unwrapped = crate::stores::signer::unwrap_gift_wrap(&*signer, &event)
            .await
            .map_err(|e| format!("unwrap_gift_wrap: {}", e))?;
        if unwrapped.rumor.kind != Kind::PrivateDirectMessage {
            return Ok(None);
        }
        let sender = unwrapped.sender.to_string();
        let rumor_p_tag = unwrapped
            .rumor
            .tags
            .iter()
            .find(|t| t.kind() == "p")
            .and_then(|t| t.content());
        let partner = if sender == our_pubkey {
            rumor_p_tag.map(|s| s.to_string()).unwrap_or_default()
        } else {
            sender.clone()
        };
        if partner.is_empty() {
            return Ok(None);
        }
        let msg = ConversationMessage::Nip17 {
            gift_wrap: event,
            rumor: unwrapped.rumor,
            sender: unwrapped.sender,
        };
        upsert_message(msg, partner.clone());
        Ok(Some(partner))
    } else if event.kind == Kind::EncryptedDirectMessage {
        let partner = determine_partner_pubkey(&event, our_pubkey, None)
            .ok_or_else(|| "Could not determine partner pubkey".to_string())?;
        let msg = ConversationMessage::Nip04 { event };
        upsert_message(msg, partner.clone());
        Ok(Some(partner))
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
    for msg in all_messages {
        if msg.kind == Kind::GiftWrap {
            let Some(ref signer) = gift_signer else {
                log::error!("Failed to unwrap gift wrap: no signer available");
                continue;
            };
            match crate::stores::signer::unwrap_gift_wrap(&**signer, &msg).await {
                Ok(unwrapped) => {
                    if unwrapped.rumor.kind == Kind::PrivateDirectMessage {
                        let sender_pubkey = unwrapped.sender.to_string();
                        let other_pubkey = if sender_pubkey == pubkey_str {
                            unwrapped
                                .rumor
                                .tags
                                .iter()
                                .find(|tag| tag.kind() == "p")
                                .and_then(|tag| tag.content())
                                .unwrap_or_default()
                                .to_string()
                        } else {
                            sender_pubkey
                        };
                        if other_pubkey.is_empty() {
                            log::warn!(
                                "Failed to determine conversation partner for NIP-17 message"
                            );
                            continue;
                        }
                        let conversation_msg = ConversationMessage::Nip17 {
                            gift_wrap: msg,
                            rumor: unwrapped.rumor,
                            sender: unwrapped.sender,
                        };
                        conversations
                            .entry(other_pubkey.clone())
                            .or_insert_with(|| Conversation {
                                pubkey: other_pubkey.clone(),
                                messages: Vec::new(),
                                unread_count: 0,
                            })
                            .messages
                            .push(conversation_msg);
                    }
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
            conversations
                .entry(other_pubkey.clone())
                .or_insert_with(|| Conversation {
                    pubkey: other_pubkey.clone(),
                    messages: Vec::new(),
                    unread_count: 0,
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
pub async fn send_dm(recipient_pubkey: String, content: String) -> Result<PublishResult, String> {
    use nostr::event::EventBuilder;
    let client = nostr_client::NOSTR_CLIENT
        .read()
        .as_ref()
        .ok_or("Client not initialized")?
        .clone();
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let recipient_pk = PublicKey::parse(&recipient_pubkey)
        .map_err(|e| format!("Invalid recipient pubkey: {}", e))?;
    let signer_type = crate::stores::signer::get_signer()
        .ok_or("Failed to get signer: no signer available")?;
    let sender_pk = crate::stores::nostr_client::get_cached_pubkey()
        .map_err(|e| format!("Failed to get sender pubkey: {}", e))?;
    log::info!(
        "Sending DM from {} to {}",
        sender_pk.to_hex(),
        recipient_pubkey
    );
    nostr_client::ensure_relays_ready(&client).await;
    // NIP-17: a gift wrap goes ONLY to the recipient's inbox relays and the
    // sender's own — never broadcast, which would tell every write relay
    // who is talking to whom.
    let receiver_urls = relay_urls(&recipient_inbox_relays(&client, recipient_pk).await);
    if receiver_urls.is_empty() {
        return Err(
            "Recipient has no inbox relays configured (NIP-17 kind 10050). \
                   They may not be able to receive private messages. \
                   Ask them to set up inbox relays in their Nostr client."
                .to_string(),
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
    let rumor = {
        use nostr::event::FinalizeUnsignedEvent;
        // Mirrors the removed `EventBuilder::private_msg_rumor` helper:
        // kind 14 rumor with a `p` tag for the receiver.
        let mut rumor = crate::utils::nips::nip89::tag_event_builder(
            EventBuilder::new(Kind::PrivateDirectMessage, content.clone())
                .tags([nostr::event::Tag::public_key(recipient_pk)]),
        )
        .finalize_unsigned(sender_pk);
        rumor.ensure_id();
        rumor
    };
    let signer_arc = signer_type.as_nostr_signer();
    let receiver_gift_wrap =
        crate::stores::signer::gift_wrap(&*signer_arc, recipient_pk, rumor.clone())
            .await
            .map_err(|e| format!("Failed to create receiver gift wrap: {}", e))?;
    let sender_gift_wrap =
        crate::stores::signer::gift_wrap(&*signer_arc, sender_pk, rumor.clone())
            .await
            .map_err(|e| format!("Failed to create sender gift wrap: {}", e))?;
    // The optimistic entry needs the rumor and our own wrap — exactly what
    // the relays will hand back later — before both move into the queue.
    let optimistic = build_sent_dm(
        &rumor,
        sender_gift_wrap.clone(),
        sender_pk,
        recipient_pk,
    );
    let receiver_event_id = receiver_gift_wrap.id.to_hex();
    crate::stores::publish_queue::enqueue_targeted(
        receiver_gift_wrap,
        crate::stores::publish_queue::types::QueueEventType::DirectMessage,
        receiver_urls,
        std::collections::HashMap::new(),
    )
    .await
    .map_err(|e| format!("Could not queue the message for the recipient: {e}"))?;
    crate::stores::publish_queue::enqueue_targeted(
        sender_gift_wrap,
        crate::stores::publish_queue::types::QueueEventType::DirectMessage,
        own_urls,
        std::collections::HashMap::new(),
    )
    .await
    .map_err(|e| format!("Could not queue your copy of the message: {e}"))?;
    log::info!("DM enqueued to inbox relays: {}", receiver_event_id);
    // Show the message now: append it to the conversation and the decrypted
    // view directly (both dedup by rumor id, so the relayed copy collapses
    // into it) instead of refetching every conversation — the old
    // `init_dms` here was three 10 s relay fetches plus an unwrap of every
    // gift wrap per sent message, and it replaced the store with a snapshot
    // that might not even contain the message yet. The refetch stays as the
    // fallback for a message whose optimistic shape could not be built.
    match optimistic {
        Some((message, partner)) => {
            upsert_message(message.clone(), partner.clone());
            upsert_decrypted(partner, message, content);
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
        event_id: receiver_event_id,
        queue_id: None,
        queued: true,
        successful_relays: vec![],
        failed_relays: vec![],
        event: None,
    })
}

/// Send an encrypted DM using a temporary generated key instead of the current
/// app signer. This is useful for one-off contact/reporting flows that should
/// work even when the user is not signed in.
pub async fn send_dm_with_temporary_keys(
    recipient_pubkey: String,
    content: String,
) -> Result<PublishResult, String> {
    use nostr::key::Keys;
    use nostr::event::EventBuilder;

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

    let rumor = {
        use nostr::event::FinalizeUnsignedEvent;
        // Mirrors the removed `EventBuilder::private_msg_rumor` helper:
        // kind 14 rumor with a `p` tag for the receiver.
        let mut rumor = crate::utils::nips::nip89::tag_event_builder(
            EventBuilder::new(Kind::PrivateDirectMessage, content)
                .tags([nostr::event::Tag::public_key(recipient_pk)]),
        )
        .finalize_unsigned(sender_pk);
        rumor.ensure_id();
        rumor
    };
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
}
