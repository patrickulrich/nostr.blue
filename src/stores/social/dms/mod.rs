use nostrblue_protocol::CompactSortExt;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::auth_store;
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use dioxus_stores::Store;
use nostr::prelude::{Event, EventId, Kind, PublicKey, Timestamp, UnsignedEvent};
use std::collections::HashMap;

mod crypto;
mod delivery;
mod groups;
mod inbox;
mod sync;

pub use crypto::*;
pub use delivery::*;
pub use groups::*;
pub use inbox::*;
pub use sync::*;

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
pub(super) fn is_rumor_expired(rumor: &UnsignedEvent) -> bool {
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
/// O(1) per-conversation reactive store indexed by canonical conversation key.
///
/// Using [`GlobalEntityStore`] ensures updates to one conversation dirty ONLY
/// subscribers of that specific conversation instead of waking every mounted DM view.
pub static CONVERSATIONS: GlobalEntityStore<String, Conversation> =
    Global::new(|| EntityMap::new(512));

/// Lightweight revision counter bumped whenever any conversation is inserted,
/// updated, removed, or changes unread count — subscribed to by sidebar sorting
/// and badge summaries without whole-map `GlobalStore` dirtying.
pub static CONVERSATIONS_REVISION: GlobalSignal<u64> = Signal::global(|| 0);

pub(super) fn bump_conversations_revision() {
    CONVERSATIONS_REVISION.with_mut(|rev| *rev = rev.wrapping_add(1));
}

/// O(1) per-partner reactive store of decrypted messages indexed by partner pubkey.
///
/// Using [`GlobalEntityStore`] ensures that decrypting or receiving a message in
/// one conversation dirties ONLY that partner's subscribers instead of waking
/// every mounted conversation view.
pub static DECRYPTED_BY_PARTNER: GlobalEntityStore<String, Vec<(ConversationMessage, String)>> =
    Global::new(|| EntityMap::new(512));

/// Read a single partner's decrypted messages with O(1) per-partner reactivity
/// (filtering out any newly expired NIP-40 messages).
pub fn get_decrypted_for_partner_tracked(partner: &str) -> Vec<(ConversationMessage, String)> {
    DECRYPTED_BY_PARTNER
        .resolve()
        .get_tracked(partner)
        .unwrap_or_default()
        .into_iter()
        .filter(|(m, _)| !m.is_expired())
        .collect()
}

/// Merge a batch of decrypted messages into `DECRYPTED_BY_PARTNER[partner]`.
///
/// Preserves any live-streamed messages that arrived while async decryption was
/// in flight, deduplicating by message ID, pruning expired NIP-40 messages, and
/// sorting chronologically.
pub fn merge_decrypted_for_partner(
    partner: String,
    decrypted: Vec<(ConversationMessage, String)>,
) {
    let store = DECRYPTED_BY_PARTNER.resolve();
    let mut merged = store.peek_entry(&partner).unwrap_or_default();
    merged.retain(|(m, _)| !m.is_expired());
    let mut seen: std::collections::HashSet<EventId> =
        merged.iter().map(|(m, _)| m.id()).collect();
    for (msg, content) in decrypted {
        if !msg.is_expired() && seen.insert(msg.id()) {
            merged.push((msg, content));
        }
    }
    merged.sort_compact_by_key(|(m, _)| m.created_at());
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
pub(super) fn dm_fetch_since(last_sync: Timestamp) -> Timestamp {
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
pub(super) fn determine_partner_pubkey(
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

pub(super) fn upsert_message_with_meta(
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
    let is_note_to_self = !our_hex.is_empty() && conversation_key.eq_ignore_ascii_case(&our_hex);
    let is_active = ACTIVE_DM_CONVERSATION.peek().as_deref() == Some(conversation_key.as_str());
    let msg_ts = msg.created_at().as_secs();
    let now = crate::platform::timestamp::now_secs();
    // Clamp sender-asserted rumor timestamps so a future-dated rumor cannot
    // poison `DM_LAST_READ`, lock `subject_updated_at` permanently, or hijack sorting.
    let clamped_msg_ts = msg_ts.min(now.saturating_add(MAX_CURSOR_FUTURE_SKEW_SECS));

    // Auto-advance room read cursor when a self-authored copy arrives from
    // another device (exempting note-to-self so self-notes stay surfaced until opened)
    // or when the conversation is actively open.
    let read_store = DM_LAST_READ.resolve();
    if (is_mine && !is_note_to_self) || is_active {
        let prev = read_store.peek_entry(&conversation_key).unwrap_or(0);
        if clamped_msg_ts > prev {
            read_store.insert_entry(conversation_key.clone(), clamped_msg_ts);
            persist_read_state(&read_store.snapshot_entries());
        }
    }

    let last_read = read_store.peek_entry(&conversation_key).unwrap_or(0);
    let convo_store = CONVERSATIONS.resolve();

    // Short-circuit duplicate upserts via `.peek_entry()` so re-delivered wraps
    // never dirty subscribers or bump `CONVERSATIONS_REVISION`.
    if let Some(existing) = convo_store.peek_entry(&conversation_key) {
        let already_has_msg = existing.messages.iter().any(|m| m.id() == msg.id());
        let subject_would_change = subject.is_some()
            && clamped_msg_ts >= existing.subject_updated_at
            && existing.subject != subject;
        let has_expired = existing.messages.iter().any(|m| m.is_expired());
        let expected_unread = if is_active {
            0
        } else {
            compute_unread_for_messages(&existing.messages, &our_hex, last_read)
        };
        if already_has_msg
            && !subject_would_change
            && !has_expired
            && existing.unread_count == expected_unread
        {
            return;
        }
    }

    let mut convo = convo_store
        .peek_entry(&conversation_key)
        .unwrap_or_else(|| Conversation::new_for_key(conversation_key.clone(), participants, subject.clone()));
    if subject.is_some() && clamped_msg_ts >= convo.subject_updated_at {
        convo.subject = subject;
        convo.subject_updated_at = clamped_msg_ts;
    }
    convo.messages.retain(|m| !m.is_expired());
    if !convo.messages.iter().any(|m| m.id() == msg.id()) {
        convo.messages.push(msg);
        convo.messages.sort_compact_by_key(|m| m.created_at());
    }
    convo.unread_count = if is_active {
        0
    } else {
        compute_unread_for_messages(&convo.messages, &our_hex, last_read)
    };
    convo_store.insert_entry(conversation_key, convo);
    bump_conversations_revision();
}

pub(super) fn upsert_dm_reaction(
    conversation_key: String,
    participants: Vec<String>,
    target_id: EventId,
    sender: PublicKey,
    content: String,
    created_at: u64,
) {
    let now = crate::platform::timestamp::now_secs();
    let clamped_ts = created_at.min(now.saturating_add(MAX_CURSOR_FUTURE_SKEW_SECS));
    let convo_store = CONVERSATIONS.resolve();
    let mut convo = convo_store
        .peek_entry(&conversation_key)
        .unwrap_or_else(|| Conversation::new_for_key(conversation_key.clone(), participants, None));
    let ts_key = (target_id, sender);
    if convo
        .reaction_timestamps
        .get(&ts_key)
        .is_some_and(|&prev| clamped_ts < prev)
    {
        return;
    }
    convo.reaction_timestamps.insert(ts_key, clamped_ts);
    let list = convo.reactions.entry(target_id).or_default();
    if let Some(existing) = list.iter_mut().find(|(pk, _)| *pk == sender) {
        existing.1 = content;
    } else {
        list.push((sender, content));
    }
    convo_store.insert_entry(conversation_key, convo);
    bump_conversations_revision();
}

/// Build the optimistic conversation entry for a DM we just sent, from the
/// pieces `send_dm` already holds: the kind-14/15 rumor and our own copy of the
/// gift wrap. Returns the message and its canonical conversation key in the
/// same shape [`upsert_raw_event`] produces when the relays later hand our copy
/// back — both stores dedup by rumor id, so the live copy collapses into this one.
#[cfg(test)]
pub(super) fn build_sent_dm(
    rumor: &UnsignedEvent,
    sender_gift_wrap: Event,
    sender: PublicKey,
    recipient: PublicKey,
) -> Option<(ConversationMessage, String)> {
    build_sent_dm_multi(rumor, sender_gift_wrap, sender, &[recipient])
}

pub(super) fn build_sent_dm_multi(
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


/// Get a specific conversation with O(1) per-conversation reactivity
/// (filtering out any newly expired NIP-40 messages).
pub fn get_conversation(pubkey: &str) -> Option<Conversation> {
    let mut convo = CONVERSATIONS.resolve().get_tracked(pubkey)?;
    convo.messages.retain(|m| !m.is_expired());
    Some(convo)
}
/// Get all conversations sorted with pinned rooms anchored first and then by
/// clamped last message time (filtering out expired NIP-40 messages). Synthesizes
/// stable placeholder rows for pinned non-MLS rooms whose newest wrap predates
/// the currently loaded history window.
pub fn get_conversations_sorted() -> Vec<Conversation> {
    let _rev = *CONVERSATIONS_REVISION.read();
    let pinned_rooms = DM_PREFS.read().pinned_rooms.clone();
    let max_ts = crate::platform::timestamp::now_secs().saturating_add(MAX_CURSOR_FUTURE_SKEW_SECS);
    let mut convos: Vec<Conversation> = CONVERSATIONS
        .resolve()
        .snapshot_entries()
        .into_values()
        .map(|mut c| {
            c.messages.retain(|m| !m.is_expired());
            c
        })
        .collect();
    for pinned_key in &pinned_rooms {
        if pinned_key.starts_with("mls:") {
            continue;
        }
        if !convos
            .iter()
            .any(|c| c.pubkey.eq_ignore_ascii_case(pinned_key))
        {
            convos.push(Conversation::new_for_key(
                pinned_key.clone(),
                Vec::new(),
                None,
            ));
        }
    }
    let pin_rank = |key: &str| -> usize {
        pinned_rooms
            .iter()
            .position(|k| k.eq_ignore_ascii_case(key))
            .unwrap_or(usize::MAX)
    };
    convos.sort_compact_by(|a, b| {
        let rank_a = pin_rank(&a.pubkey);
        let rank_b = pin_rank(&b.pubkey);
        rank_a.cmp(&rank_b).then_with(|| {
            let last_a = a
                .messages
                .last()
                .map(|m| m.created_at().as_secs().min(max_ts))
                .unwrap_or(0);
            let last_b = b
                .messages
                .last()
                .map(|m| m.created_at().as_secs().min(max_ts))
                .unwrap_or(0);
            last_b.cmp(&last_a)
        })
    });
    convos
}

