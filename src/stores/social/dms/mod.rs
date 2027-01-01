use nostrblue_protocol::CompactSortExt;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::auth_store;
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use dioxus_stores::Store;
use nostr::prelude::{Event, EventId, Kind, PublicKey, Timestamp, UnsignedEvent};
use std::collections::{BTreeMap, HashMap, HashSet};

mod crypto;
mod delivery;
mod groups;
mod inbox;
mod search;
mod sync;

pub use crypto::*;
pub use delivery::*;
pub use groups::*;
pub use inbox::*;
pub use search::*;
pub use sync::*;

#[cfg(test)]
pub(crate) static DM_STORE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
        nostrblue_protocol::event::tags_expired_at(
            self.tags(),
            crate::platform::timestamp::now_secs(),
        )
    }
}

/// Check whether an unwrapped NIP-17 rumor has passed its NIP-40 `expiration`.
pub(super) fn is_rumor_expired(rumor: &UnsignedEvent) -> bool {
    nostrblue_protocol::event::tags_expired_at(
        &rumor.tags,
        crate::platform::timestamp::now_secs(),
    )
}

/// Bounded in-memory orphan deletion tombstones (`(target_rumor_id, deleter_pubkey)`)
/// and out-of-order reactions (`target_rumor_id -> Vec<DmReaction>`) stored outside
/// `CONVERSATIONS` so unsolicited `kind:5` / `kind:7` wraps never fabricate ghost
/// Message Request rows (`W2-P1-16`). Cleared on logout in `dms::clear_caches()`.
const MAX_ORPHAN_DELETION_TOMBSTONES: usize = 2_048;
const MAX_ORPHAN_REACTION_TARGETS: usize = 1_024;
const MAX_ORPHAN_REACTIONS_PER_TARGET: usize = 64;

static ORPHAN_DELETION_TOMBSTONES: std::sync::OnceLock<
    std::sync::Mutex<lru::LruCache<(EventId, PublicKey), ()>>,
> = std::sync::OnceLock::new();
static ORPHAN_REACTIONS: std::sync::OnceLock<
    std::sync::Mutex<lru::LruCache<EventId, Vec<DmReaction>>>,
> = std::sync::OnceLock::new();

fn orphan_deletion_tombstones()
-> &'static std::sync::Mutex<lru::LruCache<(EventId, PublicKey), ()>> {
    ORPHAN_DELETION_TOMBSTONES.get_or_init(|| {
        std::sync::Mutex::new(lru::LruCache::new(
            std::num::NonZeroUsize::new(MAX_ORPHAN_DELETION_TOMBSTONES).unwrap(),
        ))
    })
}

fn orphan_reactions() -> &'static std::sync::Mutex<lru::LruCache<EventId, Vec<DmReaction>>> {
    ORPHAN_REACTIONS.get_or_init(|| {
        std::sync::Mutex::new(lru::LruCache::new(
            std::num::NonZeroUsize::new(MAX_ORPHAN_REACTION_TARGETS).unwrap(),
        ))
    })
}

pub(super) fn record_orphan_deletion_tombstone(target_id: EventId, deleter: PublicKey) {
    let mut cache = orphan_deletion_tombstones()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache.put((target_id, deleter), ());
}

pub(super) fn is_orphan_rumor_deleted_by(rumor_id: &EventId, author: &PublicKey) -> bool {
    let cache = orphan_deletion_tombstones()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache.peek(&(*rumor_id, *author)).is_some()
}

fn record_orphan_reaction(target_id: EventId, reaction: DmReaction) {
    let mut cache = orphan_reactions()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let list = if let Some(existing) = cache.get_mut(&target_id) {
        existing
    } else {
        cache.put(target_id, Vec::new());
        cache.get_mut(&target_id).unwrap()
    };
    let norm = normalize_dm_reaction_emoji(&reaction.emoji);
    if let Some(slot) = list
        .iter_mut()
        .find(|r| r.sender == reaction.sender && normalize_dm_reaction_emoji(&r.emoji) == norm)
    {
        if reaction.created_at >= slot.created_at {
            *slot = reaction;
        }
    } else if list.len() < MAX_ORPHAN_REACTIONS_PER_TARGET {
        list.push(reaction);
    }
}

fn take_orphan_reactions(target_id: &EventId) -> Vec<DmReaction> {
    let mut cache = orphan_reactions()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache.pop(target_id).unwrap_or_default()
}

fn prune_orphan_reaction_by_rumor_id(rumor_id: EventId, deleter: PublicKey) {
    let mut cache = orphan_reactions()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for (_, list) in cache.iter_mut() {
        list.retain(|r| !(r.rumor_id == rumor_id && r.sender == deleter));
    }
}

pub(super) fn clear_orphan_dm_tombstones_and_reactions() {
    if let Some(m) = ORPHAN_DELETION_TOMBSTONES.get() {
        m.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    if let Some(m) = ORPHAN_REACTIONS.get() {
        m.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

/// Collect lowercased `@handle` identifiers for the signed-in user from their
/// cached profile (`name`, `display_name`, and `nip05` local-part / full address)
/// for NIP-17 group DM `MentionsOnly` detection (`Phase 0.2`).
pub(crate) fn own_mention_handles_for(our_hex: &str) -> Vec<String> {
    let mut handles: Vec<String> = Vec::new();
    if our_hex.trim().is_empty() || dioxus::core::Runtime::try_current().is_none() {
        return handles;
    }
    if let Some(prof) = crate::stores::profiles::get_cached_profile(our_hex) {
        let mut push_handle = |raw: &str| {
            let trimmed = raw.trim().trim_start_matches('@').to_ascii_lowercase();
            if trimmed.len() >= 2 && !handles.contains(&trimmed) {
                handles.push(trimmed);
            }
        };
        if let Some(ref n) = prof.name {
            push_handle(n);
        }
        if let Some(ref d) = prof.display_name {
            push_handle(d);
        }
        if let Some(ref n5) = prof.nip05 {
            push_handle(n5);
            if let Some((local, _)) = n5.split_once('@')
                && !local.eq_ignore_ascii_case("_")
            {
                push_handle(local);
            }
        }
    }
    handles
}

fn plaintext_mentions_pubkey_or_handle(
    text: &str,
    our_hex: &str,
    own_handles: &[String],
) -> bool {
    use nostr::nips::nip19::{FromBech32, Nip19};

    if text.is_empty() || our_hex.is_empty() {
        return false;
    }
    // 1. Explicit `nostr:npub1...` or `nostr:nprofile1...` mentions.
    let lower = text.to_ascii_lowercase();
    for (idx, _) in lower.match_indices("nostr:") {
        let rest = &lower[idx + "nostr:".len()..];
        let token: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        if let Ok(parsed) = Nip19::from_bech32(&token) {
            let matched = match parsed {
                Nip19::Pubkey(pk) => pk.to_hex().eq_ignore_ascii_case(our_hex),
                Nip19::Profile(prof) => prof.public_key.to_hex().eq_ignore_ascii_case(our_hex),
                _ => false,
            };
            if matched {
                return true;
            }
        }
    }
    // 2. Explicit `@handle` word-boundary mentions matching our profile handle(s).
    if !own_handles.is_empty() {
        for (idx, _) in lower.match_indices('@') {
            let preceded_by_word = lower[..idx]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
            if preceded_by_word {
                continue;
            }
            let after = &lower[idx + 1..];
            for h in own_handles {
                if let Some(rem) = after.strip_prefix(h.as_str()) {
                    let followed_by_word = rem
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-');
                    if !followed_by_word {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Returns `true` iff a multi-party NIP-17 group DM message explicitly mentions
/// `our_hex` via `nostr:npub1…` / `nostr:nprofile1…` / `@handle` in its body
/// OR directly replies (`e` tag) to a message authored by `our_hex` (`Phase 0.2`).
///
/// Necessary because NIP-17 requires `p`-tagging every participant on every
/// group message, so `p`-tag presence cannot distinguish mentions in group DMs.
pub(crate) fn rumor_explicitly_mentions_us(
    msg: &ConversationMessage,
    convo_messages: &[ConversationMessage],
    our_hex: &str,
    own_handles: &[String],
) -> bool {
    if our_hex.is_empty() {
        return false;
    }
    if let Some(reply_id) = msg.reply_to_id()
        && convo_messages
            .iter()
            .any(|m| m.id() == reply_id && m.sender().to_hex().eq_ignore_ascii_case(our_hex))
    {
        return true;
    }
    match msg {
        ConversationMessage::Nip17 { rumor, .. } => {
            plaintext_mentions_pubkey_or_handle(&rumor.content, our_hex, own_handles)
        }
        ConversationMessage::Nip04 { .. } => false,
    }
}

/// Sweep expired NIP-40 DM messages across `CONVERSATIONS`, `DECRYPTED_BY_PARTNER`,
/// `GIFT_WRAP_CACHE`, and persisted `nb_dm_unwrap_index_v1`, recomputing unread
/// counts and bumping `CONVERSATIONS_REVISION` whenever anything changed (`W2-P1-14`).
pub fn sweep_expired_messages() -> usize {
    let now = crate::platform::timestamp::now_secs();
    let mut removed_count = 0usize;

    if dioxus::core::Runtime::try_current().is_some() {
        let our_hex = auth_store::get_pubkey()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let active_key = ACTIVE_DM_CONVERSATION.peek().clone();
        let prefs = DM_PREFS.peek().clone();
        let read_store = DM_LAST_READ.resolve();
        let drafts_store = DM_DRAFTS.resolve();
        let deliveries = DM_DELIVERY_STATUS.resolve().snapshot_entries();
        let convo_store = CONVERSATIONS.resolve();
        let convo_snapshot = convo_store.snapshot_entries();
        let mut convo_changed = false;

        for (key, mut convo) in convo_snapshot {
            let before = convo.messages.len();
            let mut expired_ids: Vec<EventId> = Vec::new();
            convo.messages.retain(|m| {
                let expired = nostrblue_protocol::event::tags_expired_at(m.tags(), now);
                if expired {
                    expired_ids.push(m.id());
                }
                !expired
            });
            if convo.messages.len() != before {
                removed_count += before - convo.messages.len();
                convo_changed = true;
                for tid in &expired_ids {
                    convo.reactions.remove(tid);
                    convo.reaction_timestamps.retain(|(mid, _, _), _| mid != tid);
                }
                let is_pinned = prefs
                    .pinned_rooms
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(&key));
                let has_draft = drafts_store
                    .peek_entry(&key)
                    .is_some_and(|d| !d.trim().is_empty());
                let has_pending = deliveries.values().any(|rec| {
                    rec.conversation_key.eq_ignore_ascii_case(&key)
                        && matches!(rec.status, DmDeliveryStatus::Sending)
                });
                if convo.messages.is_empty() && !is_pinned && !has_draft && !has_pending {
                    convo_store.remove_entry(&key);
                } else {
                    let is_active = active_key.as_deref() == Some(key.as_str());
                    convo.unread_count = if is_active {
                        0
                    } else {
                        let last_read = read_store.peek_entry(&key).unwrap_or(0);
                        compute_unread_for_messages(&convo.messages, &our_hex, last_read)
                    };
                    convo_store.insert_entry(key.clone(), convo);
                }
            }
        }

        let dec_store = DECRYPTED_BY_PARTNER.resolve();
        let dec_snapshot = dec_store.snapshot_entries();
        for (partner, mut list) in dec_snapshot {
            let before = list.len();
            list.retain(|(m, _)| !nostrblue_protocol::event::tags_expired_at(m.tags(), now));
            if list.len() != before {
                convo_changed = true;
                if list.is_empty() {
                    dec_store.remove_entry(&partner);
                } else {
                    dec_store.insert_entry(partner, list);
                }
            }
        }

        if convo_changed {
            bump_conversations_revision();
        }
    }

    removed_count += crypto::prune_expired_gift_wrap_cache(now);
    removed_count
}

/// A single gift-wrapped NIP-17 kind-7 reaction on a DM message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DmReaction {
    /// Rumor ID of the kind-7 reaction (used to target private NIP-09 kind-5
    /// unreacts and match deletion tombstones).
    pub rumor_id: EventId,
    /// Verified sender public key (from the NIP-59 seal).
    pub sender: PublicKey,
    /// Normalized reaction emoji or `:shortcode:` (e.g. `"❤️"`, `"🔥"`, `":nostr:"`).
    pub emoji: String,
    /// Optional validated public HTTPS image URL from NIP-30 `["emoji", shortcode, url]`.
    pub emoji_url: Option<String>,
    /// Clamped unix timestamp (seconds) of the reaction rumor.
    pub created_at: u64,
}

/// Aggregated multi-emoji DM reaction pill ready for UI rendering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AggregatedDmReaction {
    /// Normalized emoji glyph or `:shortcode:`.
    pub emoji: String,
    /// Optional validated public HTTPS image URL for NIP-30 custom emojis.
    pub emoji_url: Option<String>,
    /// Number of distinct participants who reacted with this emoji.
    pub count: usize,
    /// If the signed-in user reacted with this emoji, their reaction's rumor ID
    /// so clicking the active pill toggles unreact via private NIP-09 `kind:5`.
    pub my_reaction_id: Option<EventId>,
}

/// Normalize NIP-25 / NIP-17 reaction content (`""` and `"+"` map to `"❤️"`).
pub fn normalize_dm_reaction_emoji(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "+" {
        "❤️".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Extract a validated public HTTPS NIP-30 custom emoji URL matching `:shortcode:`
/// in `emoji` from `tags`.
pub fn extract_nip30_reaction_emoji_url(
    emoji: &str,
    tags: &nostr::event::Tags,
) -> Option<String> {
    let trimmed = emoji.trim();
    let shortcode = trimmed
        .strip_prefix(':')
        .and_then(|s| s.strip_suffix(':'))
        .filter(|s| crate::utils::custom_emoji::is_valid_shortcode(s))?;
    for tag in tags.iter().filter(|t| t.kind() == "emoji") {
        let slice = tag.as_slice();
        if slice.get(1).map(String::as_str) == Some(shortcode)
            && let Some(raw_url) = slice.get(2).map(|s| s.trim())
            && nostrblue_protocol::validation::is_public_media_url(raw_url)
        {
            return Some(raw_url.to_string());
        }
    }
    None
}

/// Deduplicate DM reactions by `(sender, emoji)` (allowing a single sender to
/// react with multiple distinct emojis on the same message) and return pills
/// sorted deterministically by count descending then emoji ascending.
pub fn aggregate_dm_reactions(
    reactions: &[DmReaction],
    our_pubkey_hex: &str,
) -> Vec<AggregatedDmReaction> {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut buckets: BTreeMap<String, (usize, Option<String>, Option<EventId>)> = BTreeMap::new();
    for rx in reactions {
        let norm = normalize_dm_reaction_emoji(&rx.emoji);
        let sender_lc = rx.sender.to_hex().to_ascii_lowercase();
        if !seen.insert((sender_lc.clone(), norm.clone())) {
            continue;
        }
        let slot = buckets.entry(norm).or_insert((0, None, None));
        slot.0 += 1;
        if slot.1.is_none()
            && let Some(ref url) = rx.emoji_url
            && nostrblue_protocol::validation::is_public_media_url(url)
        {
            slot.1 = Some(url.clone());
        }
        if !our_pubkey_hex.is_empty() && sender_lc.eq_ignore_ascii_case(our_pubkey_hex) {
            slot.2 = Some(rx.rumor_id);
        }
    }
    let mut out: Vec<AggregatedDmReaction> = buckets
        .into_iter()
        .map(|(emoji, (count, emoji_url, my_reaction_id))| AggregatedDmReaction {
            emoji,
            emoji_url,
            count,
            my_reaction_id,
        })
        .collect();
    out.sort_compact_by(|a, b| b.count.cmp(&a.count).then_with(|| a.emoji.cmp(&b.emoji)));
    out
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
    /// Keyed logically per `(sender, emoji)` so each sender can attach multiple
    /// distinct emojis (including NIP-30 custom emojis) to the same message.
    pub reactions: HashMap<EventId, Vec<DmReaction>>,
    /// Timestamp per `(target_id, sender, normalized_emoji)` so older replays
    /// never overwrite newer rumors for the same `(sender, emoji)` pair.
    pub reaction_timestamps: HashMap<(EventId, PublicKey, String), u64>,
    /// Private NIP-09 (`kind:5`) deletion tombstones mapping
    /// `deleted_rumor_id -> set of verified author pubkeys who deleted it`.
    /// Kept across out-of-order syncs while preventing forged cross-author deletions.
    pub deleted_rumors: HashMap<EventId, HashSet<PublicKey>>,
    pub unread_count: usize,
}
impl Conversation {
    pub fn is_group(&self) -> bool {
        self.participants.len() > 1
    }
    pub fn is_rumor_deleted_by(&self, rumor_id: &EventId, author: &PublicKey) -> bool {
        self.deleted_rumors
            .get(rumor_id)
            .is_some_and(|deleters| deleters.contains(author))
    }
    pub(super) fn apply_reaction_in_place(
        &mut self,
        target_id: EventId,
        mut reaction: DmReaction,
        max_ts: u64,
    ) -> bool {
        if self.is_rumor_deleted_by(&reaction.rumor_id, &reaction.sender) {
            return false;
        }
        let norm_emoji = normalize_dm_reaction_emoji(&reaction.emoji);
        let clamped_ts = reaction.created_at.min(max_ts);
        let ts_key = (target_id, reaction.sender, norm_emoji.clone());
        if self
            .reaction_timestamps
            .get(&ts_key)
            .is_some_and(|&prev| clamped_ts < prev)
        {
            return false;
        }
        self.reaction_timestamps.insert(ts_key, clamped_ts);
        reaction.emoji = norm_emoji.clone();
        reaction.created_at = clamped_ts;
        let list = self.reactions.entry(target_id).or_default();
        if let Some(existing) = list
            .iter_mut()
            .find(|r| r.sender == reaction.sender && normalize_dm_reaction_emoji(&r.emoji) == norm_emoji)
        {
            *existing = reaction;
        } else {
            list.push(reaction);
        }
        true
    }
    /// Record verified private NIP-09 deletion tombstones for `deleter` and
    /// remove any matching messages or reactions authored by `deleter`.
    /// Returns the IDs of removed DM messages (for pruning `DECRYPTED_BY_PARTNER`).
    pub(super) fn apply_deletions_in_place(
        &mut self,
        deleter: PublicKey,
        target_ids: &[EventId],
    ) -> Vec<EventId> {
        let mut removed_msg_ids = Vec::new();
        for &tid in target_ids {
            self.deleted_rumors.entry(tid).or_default().insert(deleter);

            let before_len = self.messages.len();
            self.messages
                .retain(|m| !(m.id() == tid && m.sender() == deleter));
            if self.messages.len() < before_len {
                removed_msg_ids.push(tid);
                self.reactions.remove(&tid);
                self.reaction_timestamps
                    .retain(|(msg_id, _, _), _| *msg_id != tid);
            }

            let mut empty_targets = Vec::new();
            let mut cleared_ts_keys: Vec<(EventId, PublicKey, String)> = Vec::new();
            for (&msg_id, list) in self.reactions.iter_mut() {
                list.retain(|r| {
                    let remove = r.rumor_id == tid && r.sender == deleter;
                    if remove {
                        cleared_ts_keys.push((
                            msg_id,
                            r.sender,
                            normalize_dm_reaction_emoji(&r.emoji),
                        ));
                    }
                    !remove
                });
                if list.is_empty() {
                    empty_targets.push(msg_id);
                }
            }
            for msg_id in empty_targets {
                self.reactions.remove(&msg_id);
            }
            for key in cleared_ts_keys {
                self.reaction_timestamps.remove(&key);
            }
        }
        removed_msg_ids
    }
    pub(crate) fn new_for_key(
        key: String,
        participants: Vec<String>,
        subject: Option<String>,
    ) -> Self {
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
            deleted_rumors: HashMap::new(),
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

/// Typed decryption state for a DM message body so transient signer or
/// decryption failures stay retryable instead of persisting as a magic string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecryptedMessageBody {
    Plaintext(String),
    DecryptFailed { reason: String, retryable: bool },
}

impl DecryptedMessageBody {
    pub fn as_plaintext(&self) -> Option<&str> {
        match self {
            Self::Plaintext(text) => Some(text.as_str()),
            Self::DecryptFailed { .. } => None,
        }
    }

    pub fn is_failed(&self) -> bool {
        matches!(self, Self::DecryptFailed { .. })
    }
}

/// O(1) per-partner reactive store of decrypted messages indexed by partner pubkey.
///
/// Using [`GlobalEntityStore`] ensures that decrypting or receiving a message in
/// one conversation dirties ONLY that partner's subscribers instead of waking
/// every mounted conversation view.
pub static DECRYPTED_BY_PARTNER: GlobalEntityStore<
    String,
    Vec<(ConversationMessage, DecryptedMessageBody)>,
> = Global::new(|| EntityMap::new(512));

/// Read a single partner's decrypted messages with O(1) per-partner reactivity
/// (filtering out any newly expired NIP-40 messages).
pub fn get_decrypted_for_partner_tracked(
    partner: &str,
) -> Vec<(ConversationMessage, DecryptedMessageBody)> {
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
/// in flight, upgrades previously failed entries when retry succeeds, prunes
/// expired NIP-40 messages, and sorts chronologically.
pub fn merge_decrypted_for_partner(
    partner: String,
    decrypted: Vec<(ConversationMessage, DecryptedMessageBody)>,
) {
    let convo_opt = CONVERSATIONS.resolve().peek_entry(&partner);
    let store = DECRYPTED_BY_PARTNER.resolve();
    let mut merged = store.peek_entry(&partner).unwrap_or_default();
    merged.retain(|(m, _)| {
        !m.is_expired()
            && !convo_opt
                .as_ref()
                .is_some_and(|c| c.is_rumor_deleted_by(&m.id(), &m.sender()))
    });
    let mut index_by_id: HashMap<EventId, usize> = merged
        .iter()
        .enumerate()
        .map(|(idx, (m, _))| (m.id(), idx))
        .collect();
    for (msg, body) in decrypted {
        if msg.is_expired()
            || convo_opt
                .as_ref()
                .is_some_and(|c| c.is_rumor_deleted_by(&msg.id(), &msg.sender()))
        {
            continue;
        }
        let id = msg.id();
        if let Some(&idx) = index_by_id.get(&id) {
            let existing_failed = merged[idx].1.is_failed();
            if existing_failed || !body.is_failed() {
                merged[idx] = (msg, body);
            }
        } else {
            index_by_id.insert(id, merged.len());
            merged.push((msg, body));
        }
    }
    merged.sort_compact_by_key(|(m, _)| m.created_at());
    store.insert_entry(partner, merged);
}

/// Remove tombstoned message IDs from `DECRYPTED_BY_PARTNER[partner]`.
pub(super) fn prune_decrypted_messages(partner: &str, removed_ids: &[EventId]) {
    if removed_ids.is_empty() || dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let store = DECRYPTED_BY_PARTNER.resolve();
    if let Some(mut list) = store.peek_entry(partner) {
        let before = list.len();
        list.retain(|(m, _)| !removed_ids.contains(&m.id()));
        if list.len() < before {
            store.insert_entry(partner.to_string(), list);
        }
    }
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
    if msg.is_expired() || is_orphan_rumor_deleted_by(&msg.id(), &msg.sender()) {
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

    // Short-circuit tombstoned or duplicate upserts via `.peek_entry()` so
    // deleted messages never resurrect and re-delivered wraps never dirty
    // subscribers or bump `CONVERSATIONS_REVISION`.
    if let Some(existing) = convo_store.peek_entry(&conversation_key) {
        if existing.is_rumor_deleted_by(&msg.id(), &msg.sender()) {
            return;
        }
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
    if convo.is_rumor_deleted_by(&msg.id(), &msg.sender()) {
        return;
    }
    if subject.is_some() && clamped_msg_ts >= convo.subject_updated_at {
        convo.subject = subject;
        convo.subject_updated_at = clamped_msg_ts;
    }
    convo.messages.retain(|m| !m.is_expired());
    if !convo.messages.iter().any(|m| m.id() == msg.id()) {
        let msg_id = msg.id();
        convo.messages.push(msg);
        convo.messages.sort_compact_by_key(|m| m.created_at());
        let max_ts = now.saturating_add(MAX_CURSOR_FUTURE_SKEW_SECS);
        for orphan_rxn in take_orphan_reactions(&msg_id) {
            if !is_orphan_rumor_deleted_by(&orphan_rxn.rumor_id, &orphan_rxn.sender) {
                let _ = convo.apply_reaction_in_place(msg_id, orphan_rxn, max_ts);
            }
        }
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
    _participants: Vec<String>,
    target_id: EventId,
    reaction: DmReaction,
) {
    if is_orphan_rumor_deleted_by(&reaction.rumor_id, &reaction.sender) {
        return;
    }
    let max_ts = crate::platform::timestamp::now_secs().saturating_add(MAX_CURSOR_FUTURE_SKEW_SECS);
    let convo_store = CONVERSATIONS.resolve();
    // W2-P1-16: Never fabricate a new empty Conversation row for an unsolicited
    // or out-of-order `kind:7` reaction; hold it in `ORPHAN_REACTIONS` instead.
    let Some(mut convo) = convo_store.peek_entry(&conversation_key) else {
        record_orphan_reaction(target_id, reaction);
        return;
    };
    if !convo.apply_reaction_in_place(target_id, reaction, max_ts) {
        return;
    }
    convo_store.insert_entry(conversation_key, convo);
    bump_conversations_revision();
}

/// Apply verified private NIP-09 (`kind:5`) deletion tombstones to one
/// conversation (when `conversation_key` is known from rumor `p` tags) or across
/// loaded conversations matching the deleted target IDs (fallback for `p`-tagless
/// gift-wrapped deletion rumors).
///
/// Out-of-order / unsolicited `kind:5` wraps whose conversation does not exist
/// in `CONVERSATIONS` are recorded in `ORPHAN_DELETION_TOMBSTONES` without ever
/// fabricating ghost Message Request rows (`W2-P1-16`).
pub(super) fn apply_dm_deletion_tombstones(
    conversation_key: Option<String>,
    _participants: Vec<String>,
    deleter: PublicKey,
    target_ids: &[EventId],
) {
    if target_ids.is_empty() {
        return;
    }
    for &tid in target_ids {
        record_orphan_deletion_tombstone(tid, deleter);
        prune_orphan_reaction_by_rumor_id(tid, deleter);
    }
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let our_hex = auth_store::get_pubkey()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let active_key = ACTIVE_DM_CONVERSATION.peek().clone();
    let read_store = DM_LAST_READ.resolve();
    let convo_store = CONVERSATIONS.resolve();

    if let Some(key) = conversation_key {
        let Some(mut convo) = convo_store.peek_entry(&key) else {
            return;
        };
        let removed_msgs = convo.apply_deletions_in_place(deleter, target_ids);
        let is_active = active_key.as_deref() == Some(convo.pubkey.as_str());
        convo.unread_count = if is_active {
            0
        } else {
            let last_read = read_store.peek_entry(&key).unwrap_or(0);
            compute_unread_for_messages(&convo.messages, &our_hex, last_read)
        };
        convo_store.insert_entry(key.clone(), convo);
        prune_decrypted_messages(&key, &removed_msgs);
        bump_conversations_revision();
        return;
    }

    // Fallback when a gift-wrapped `kind:5` rumor omitted `p` tags (including
    // `p`-tagless self deletions): scan loaded conversations for matching
    // messages or reactions authored by `deleter`.
    let snapshot = convo_store.snapshot_entries();
    let mut matched_any = false;
    for (key, mut convo) in snapshot {
        let has_target = target_ids.iter().any(|tid| {
            convo
                .messages
                .iter()
                .any(|m| m.id() == *tid && m.sender() == deleter)
                || convo
                    .reactions
                    .values()
                    .any(|list| list.iter().any(|r| r.rumor_id == *tid && r.sender == deleter))
        });
        if !has_target {
            continue;
        }
        matched_any = true;
        let removed_msgs = convo.apply_deletions_in_place(deleter, target_ids);
        let is_active = active_key.as_deref() == Some(convo.pubkey.as_str());
        convo.unread_count = if is_active {
            0
        } else {
            let last_read = read_store.peek_entry(&key).unwrap_or(0);
            compute_unread_for_messages(&convo.messages, &our_hex, last_read)
        };
        convo_store.insert_entry(key.clone(), convo);
        prune_decrypted_messages(&key, &removed_msgs);
    }
    if matched_any {
        bump_conversations_revision();
    }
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

