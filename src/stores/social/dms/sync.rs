use nostrblue_protocol::CompactSortExt;
use super::*;
use crate::stores::entity_store::EntityStoreExt;
use crate::stores::{auth_store, nostr_client, relay};
use dioxus::signals::ReadableExt;
use nostr::prelude::{Event, EventId, Filter, Kind, PublicKey, Timestamp};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

enum ClassifiedGiftWrap {
    RoutedElsewhere,
    Reaction {
        convo_key: String,
        participants: Vec<String>,
        target_id: EventId,
        reaction: DmReaction,
    },
    Deletion {
        convo_key: Option<String>,
        participants: Vec<String>,
        deleter: PublicKey,
        target_ids: Vec<EventId>,
    },
    Message {
        convo_key: String,
        participants: Vec<String>,
        subject: Option<String>,
        msg: Box<ConversationMessage>,
    },
}

/// Unified NIP-59 gift-wrap demuxer shared by live (`upsert_raw_event`) and
/// batch (`ingest_dm_events_batch`) paths so Marmot inbox payloads
/// (`442`/`444`/`461`/`1159`), Close Friends, Story view receipts, NIP-99
/// commerce rumors, and NIP-17 DMs are classified identically on both live and
/// historical syncs.
fn classify_unwrapped_gift_wrap(
    event: Event,
    raw: crate::stores::signer::UnwrappedGiftWithRaw,
    our_pubkey: &str,
) -> ClassifiedGiftWrap {
    let unwrapped = raw.unwrapped;
    let rumor_kind = unwrapped.rumor.kind.as_u16();
    // Route Marmot MLS account-inbox rumors (442 PQ Welcome, 444 classical
    // Welcome, 1159 group recovery) directly to marmot_store with the
    // pre-decrypted seal+rumor JSON so MDK's NostrInboxSealer runs full
    // validation with zero double signer prompts.
    // Note: kind 461 (sibling Welcome) is an inner MLS application message
    // inside the trusted Device Group, not an outer NIP-59 gift wrap.
    if matches!(
        rumor_kind,
        nostrblue_protocol::marmot_types::KIND_PQ_WELCOME_RUMOR
            | nostrblue_protocol::marmot_types::KIND_WELCOME_RUMOR
            | nostrblue_protocol::marmot_types::KIND_GROUP_RECOVERY_RUMOR
    ) {
        crate::stores::social::marmot_store::ingest_unwrapped_inbox_gift_wrap(
            event.as_json(),
            raw.seal_json,
            raw.rumor_json,
            event.id.to_hex(),
        );
        return ClassifiedGiftWrap::RoutedElsewhere;
    }

    // Route Marmot device-pairing SAS rumors (kinds 452..=456) out of NIP-17 DMs.
    if (452..=456).contains(&rumor_kind) {
        if unwrapped.sender.to_hex().eq_ignore_ascii_case(our_pubkey) {
            let content = unwrapped.rumor.content.clone();
            let created_at = unwrapped.rumor.created_at.as_secs();
            crate::platform::spawn::spawn_forever_catch_unwind(
                "marmot_pairing_rx",
                async move {
                    if let Err(e) = crate::stores::social::marmot_store::pairing_handle_message(
                        rumor_kind, content, created_at,
                    )
                    .await
                    {
                        log::warn!("Marmot pairing message (kind {rumor_kind}) handling failed: {e}");
                    }
                },
            );
        }
        return ClassifiedGiftWrap::RoutedElsewhere;
    }

    // Route Close Friends photos/stories, private media interactions, and
    // story view receipts out of DM conversations on the shared kind-1059 stream.
    if nostrblue_protocol::close_friends::is_close_friends_post_rumor(&unwrapped.rumor) {
        crate::stores::close_friends_store::ingest_unwrapped_post(&unwrapped);
        return ClassifiedGiftWrap::RoutedElsewhere;
    }
    if crate::stores::close_friends_store::is_known_close_friends_engagement(&unwrapped.rumor) {
        crate::stores::close_friends_store::ingest_unwrapped_interaction(&unwrapped);
        return ClassifiedGiftWrap::RoutedElsewhere;
    }
    if nostrblue_protocol::close_friends::is_story_view_receipt_rumor(&unwrapped.rumor) {
        crate::stores::stories_store::ingest_unwrapped_view_receipt(&unwrapped);
        return ClassifiedGiftWrap::RoutedElsewhere;
    }

    // Route NIP-99 / Open Markets encrypted orders (kind 16) and payment
    // receipts (kind 17) out of plain DM conversations into shop_store
    // (buffered in `nostrblue_core::lifecycle` if the shop chunk hasn't mounted).
    #[cfg(feature = "marketplace")]
    if nostrblue_protocol::nip99_commerce::is_commerce_rumor(&unwrapped.rumor) {
        nostrblue_core::lifecycle::ingest_commerce_rumor(event.id.to_hex(), &unwrapped);
        return ClassifiedGiftWrap::RoutedElsewhere;
    }

    // Private NIP-09 (`kind:5`) gift-wrapped deletion rumors for DM messages
    // and DM reactions. Handled before requiring `p` tags so both standard
    // `p`-tagged NIP-17 deletions (1:1 & groups) and `p`-tagless external
    // deletions are honored (subject to strict author verification on apply).
    if unwrapped.rumor.kind == Kind::EventDeletion {
        let mut target_ids: Vec<EventId> = Vec::new();
        for id in unwrapped.rumor.tags.event_ids() {
            if !target_ids.contains(&id) {
                target_ids.push(id);
            }
        }
        if target_ids.is_empty() {
            return ClassifiedGiftWrap::RoutedElsewhere;
        }
        // W2-P1-16: Only classify a conversation key when the deletion rumor
        // carries at least one valid `p` tag. A `p`-tagless self `kind:5`
        // deletion must yield `convo_key = None` so `apply_dm_deletion_tombstones`
        // scans all loaded conversations instead of misrouting to Note-to-Self.
        let has_valid_p_tag = unwrapped.rumor.tags.iter().any(|t| {
            t.kind() == "p"
                && t.content()
                    .and_then(|raw| PublicKey::parse(raw).ok())
                    .is_some()
        });
        let (convo_key, participants) = if has_valid_p_tag {
            match classify_nip17_conversation(&unwrapped.rumor, unwrapped.sender, our_pubkey) {
                Some((ck, parts, _)) => (Some(ck), parts),
                None => (None, Vec::new()),
            }
        } else {
            (None, Vec::new())
        };
        return ClassifiedGiftWrap::Deletion {
            convo_key,
            participants,
            deleter: unwrapped.sender,
            target_ids,
        };
    }

    let Some((convo_key, participants, subject)) =
        classify_nip17_conversation(&unwrapped.rumor, unwrapped.sender, our_pubkey)
    else {
        log::warn!(
            "Ignoring NIP-17 gift wrap {}: current user is not a rumor participant",
            event.id
        );
        return ClassifiedGiftWrap::RoutedElsewhere;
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
            let raw_emoji = if unwrapped.rumor.content.trim().is_empty() {
                "+".to_string()
            } else {
                unwrapped.rumor.content.trim().to_string()
            };
            let emoji_url = extract_nip30_reaction_emoji_url(&raw_emoji, &unwrapped.rumor.tags);
            let reaction = DmReaction {
                rumor_id: unwrapped.rumor.id.unwrap_or(event.id),
                sender: unwrapped.sender,
                emoji: normalize_dm_reaction_emoji(&raw_emoji),
                emoji_url,
                created_at: unwrapped.rumor.created_at.as_secs(),
            };
            return ClassifiedGiftWrap::Reaction {
                convo_key,
                participants,
                target_id,
                reaction,
            };
        }
        return ClassifiedGiftWrap::RoutedElsewhere;
    }

    if is_rumor_expired(&unwrapped.rumor) {
        return ClassifiedGiftWrap::RoutedElsewhere;
    }

    let is_dm_kind = unwrapped.rumor.kind == Kind::PrivateDirectMessage
        || unwrapped.rumor.kind.as_u16()
            == nostrblue_protocol::nip17_media::KIND_ENCRYPTED_FILE_MESSAGE;
    if !is_dm_kind {
        return ClassifiedGiftWrap::RoutedElsewhere;
    }

    let msg = ConversationMessage::Nip17 {
        gift_wrap: event,
        rumor: unwrapped.rumor,
        sender: unwrapped.sender,
    };
    ClassifiedGiftWrap::Message {
        convo_key,
        participants,
        subject,
        msg: Box::new(msg),
    }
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
        let raw = unwrap_gift_wrap_cached_with_raw(&*signer, &event)
            .await
            .map_err(|e| format!("unwrap_gift_wrap: {}", e))?;

        match classify_unwrapped_gift_wrap(event, raw, our_pubkey) {
            ClassifiedGiftWrap::RoutedElsewhere => Ok(None),
            ClassifiedGiftWrap::Deletion {
                convo_key,
                participants,
                deleter,
                target_ids,
            } => {
                persist_unwrap_index_for_owner(our_pubkey);
                apply_dm_deletion_tombstones(convo_key, participants, deleter, &target_ids);
                Ok(None)
            }
            ClassifiedGiftWrap::Reaction {
                convo_key,
                participants,
                target_id,
                reaction,
            } => {
                persist_unwrap_index_for_owner(our_pubkey);
                upsert_dm_reaction(convo_key, participants, target_id, reaction);
                Ok(None)
            }
            ClassifiedGiftWrap::Message {
                convo_key,
                participants,
                subject,
                msg,
            } => {
                persist_unwrap_index_for_owner(our_pubkey);
                let msg = *msg;
                upsert_message_with_meta(msg.clone(), convo_key.clone(), participants, subject);
                Ok(Some((convo_key, msg)))
            }
        }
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
    } else if is_inbound && !is_room_archived_peek(&partner) {
        let feed_type = match upserted_msg {
            ConversationMessage::Nip04 { .. } => nostrblue_protocol::messaging_types::ChatFeedType::Nip04,
            ConversationMessage::Nip17 { .. } => nostrblue_protocol::messaging_types::ChatFeedType::Nip17,
        };
        let feed_enabled = is_feed_enabled_peek(feed_type);
        let notif_mode = room_notification_mode_peek(&partner);
        let allow_alert = feed_enabled
            && match notif_mode {
                nostrblue_protocol::messaging_types::ChatNotificationMode::All => true,
                nostrblue_protocol::messaging_types::ChatNotificationMode::MentionsOnly => {
                    // Direct 1:1 DMs are inherently addressed to the user; multi-party
                    // NIP-17 group DMs always `p`-tag every member, so `MentionsOnly`
                    // inspects explicit `nostr:npub1…`/`nprofile1…`/`@handle` mentions
                    // or direct replies to one of our own messages (`Phase 0.2`).
                    let convo_opt = CONVERSATIONS.resolve().peek_entry(&partner);
                    let is_group = convo_opt.as_ref().is_some_and(|c| c.is_group());
                    if !is_group {
                        true
                    } else {
                        let convo_msgs = convo_opt
                            .as_ref()
                            .map(|c| c.messages.as_slice())
                            .unwrap_or(&[]);
                        let own_handles = own_mention_handles_for(&our_hex);
                        rumor_explicitly_mentions_us(
                            &upserted_msg,
                            convo_msgs,
                            &our_hex,
                            &own_handles,
                        )
                    }
                }
                nostrblue_protocol::messaging_types::ChatNotificationMode::Muted => false,
            };
        if allow_alert {
            let sender_hex = upserted_msg.sender().to_hex();
            crate::stores::ui::notifications::dispatch_category_os_alert(
                nostrblue_protocol::notification_policy::AlertCategory::DirectMessage,
                crate::platform::os_notify::NotifyKind::DirectMessage,
                &upserted_msg.id().to_hex(),
                Some(&sender_hex),
                Some(&partner),
                upserted_msg.created_at().as_secs(),
                None,
                "New direct message",
                "You received an encrypted message",
                Some("/dms"),
                false,
                false,
                false,
            );
        }
    }

    if !auth_store::session_current(session_gen) {
        return;
    }

    // Only advance `LAST_DM_SYNC` if an initial full history sync has already
    // completed (`> 0`). Flipping `LAST_DM_SYNC` from 0 on a live event would
    // make `has_synced()` true before `init_dms()` ever ran, truncating history.
    if LAST_DM_SYNC.resolve().data().peek().as_secs() > 0 {
        *LAST_DM_SYNC.resolve().data().write() =
            Timestamp::from(crate::platform::timestamp::now_secs());
    }
}

/// Append or update a decrypted plaintext message in `DECRYPTED_BY_PARTNER[partner]`.
/// Dedups by event id (upgrading any prior `DecryptFailed` entry) and keeps the
/// list sorted by timestamp, dirtying only `partner`.
pub fn upsert_decrypted(partner: String, msg: ConversationMessage, content: String) {
    upsert_decrypted_body(partner, msg, DecryptedMessageBody::Plaintext(content));
}

/// Append or update a typed [`DecryptedMessageBody`] in `DECRYPTED_BY_PARTNER[partner]`.
pub fn upsert_decrypted_body(
    partner: String,
    msg: ConversationMessage,
    body: DecryptedMessageBody,
) {
    if msg.is_expired()
        || is_orphan_rumor_deleted_by(&msg.id(), &msg.sender())
        || CONVERSATIONS
            .resolve()
            .peek_entry(&partner)
            .is_some_and(|c| c.is_rumor_deleted_by(&msg.id(), &msg.sender()))
    {
        return;
    }
    let store = DECRYPTED_BY_PARTNER.resolve();
    let mut list = store.peek_entry(&partner).unwrap_or_default();
    if let Some(existing) = list.iter_mut().find(|(m, _)| m.id() == msg.id()) {
        if existing.1.is_failed() || !body.is_failed() {
            *existing = (msg, body);
        } else {
            return;
        }
    } else {
        list.push((msg, body));
    }
    list.sort_compact_by_key(|(m, _)| m.created_at());
    store.insert_entry(partner, list);
}

/// Serializes initial, manual, and backward-paginated DM syncs so boot
/// watchers and `/dms` route mounts never race or overwrite each other.
static INIT_DMS_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Protocol tracked by per-relay backward history cursors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DmHistoryProtocol {
    Nip17,
    Nip04Inbox,
    Nip04Outbox,
}

impl DmHistoryProtocol {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Nip17 => "NIP-17 Gift Wrap",
            Self::Nip04Inbox => "NIP-04 Inbox",
            Self::Nip04Outbox => "NIP-04 Outbox",
        }
    }
}

/// Independent backward-pagination cursor for a single `(relay_url, protocol)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DmRelayHistoryCursor {
    pub relay_url: String,
    pub protocol: DmHistoryProtocol,
    pub requested_until: Option<u64>,
    pub reached_until: Option<u64>,
    pub done: bool,
    pub stalled: bool,
    pub last_error: Option<String>,
    pub events_fetched: usize,
}

/// Aggregate summary powering the honest DM history boundary card.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct DmHistorySummary {
    pub all_done: bool,
    pub stalled_count: usize,
    pub healthy_count: usize,
    pub oldest_reached_ts: Option<u64>,
    pub relays: Vec<DmRelayHistoryCursor>,
}

/// Per-relay backward pagination cursors (cleared on logout).
pub static DM_RELAY_HISTORY: GlobalSignal<Vec<DmRelayHistoryCursor>> = Signal::global(Vec::new);

/// Snapshot the current per-relay history state for UI boundary cards & inspection.
pub fn dm_history_summary() -> DmHistorySummary {
    let relays = DM_RELAY_HISTORY.read().clone();
    if relays.is_empty() {
        return DmHistorySummary::default();
    }
    let stalled_count = relays.iter().filter(|r| r.stalled).count();
    let healthy_count = relays.iter().filter(|r| !r.stalled).count();
    let all_done = relays.iter().all(|r| r.done || r.stalled) && stalled_count == 0;
    let oldest_reached_ts = relays.iter().filter_map(|r| r.reached_until).min();
    DmHistorySummary {
        all_done,
        stalled_count,
        healthy_count,
        oldest_reached_ts,
        relays,
    }
}

/// Oldest kind-1059 gift-wrap `created_at` seen so far in this session,
/// anchoring explicit on-demand backward pagination (`A6`).
pub static DM_OLDEST_WRAP_TS: GlobalSignal<Option<u64>> = Signal::global(|| None);

/// Whether older NIP-17 gift-wrap or NIP-04 history may still exist on healthy relays.
pub static DM_HAS_MORE_HISTORY: GlobalSignal<bool> = Signal::global(|| false);

const DM_REMOTE_SIGNER_DB_UNWRAP_CAP: usize = 25;
const MAX_DEFERRED_REMOTE_WRAPS: usize = 1000;

/// Gift wraps deferred on remote signers (NIP-07/46/55) once a sync page
/// reaches [`DM_REMOTE_SIGNER_DB_UNWRAP_CAP`] uncached unwraps, drained lazily
/// when opening conversations or paging older history.
static DEFERRED_REMOTE_WRAPS: std::sync::LazyLock<Mutex<Vec<Event>>> =
    std::sync::LazyLock::new(|| Mutex::new(Vec::new()));

/// Number of encrypted gift wraps currently queued for lazy on-demand unwrapping
/// on remote signers.
pub fn deferred_remote_wrap_count() -> usize {
    DEFERRED_REMOTE_WRAPS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .len()
}

fn queue_deferred_remote_wraps(wraps: Vec<Event>) {
    if wraps.is_empty() {
        return;
    }
    let mut queue = DEFERRED_REMOTE_WRAPS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut seen_ids: std::collections::HashSet<EventId> = queue.iter().map(|e| e.id).collect();
    for ev in wraps {
        if seen_ids.insert(ev.id) {
            queue.push(ev);
        }
    }
    queue.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
    queue.truncate(MAX_DEFERRED_REMOTE_WRAPS);
}

fn take_deferred_remote_wraps(limit: usize) -> Vec<Event> {
    if limit == 0 {
        return Vec::new();
    }
    let mut queue = DEFERRED_REMOTE_WRAPS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let count = limit.min(queue.len());
    queue.drain(..count).collect()
}

/// Split incoming DM events into `(immediate, deferred)` respecting
/// `DM_REMOTE_SIGNER_DB_UNWRAP_CAP` on remote signers (`!is_local_signer`).
///
/// Always passes through NIP-04 events and already-cached/indexed gift wraps
/// (zero signer prompts), capping only uncached `Kind::GiftWrap` events to the
/// `cap` newest wraps so reloads and history pages never trigger approval storms.
fn partition_wraps_for_signer_cap_with<F>(
    events: Vec<Event>,
    is_local_signer: bool,
    cap: usize,
    is_cached: F,
) -> (Vec<Event>, Vec<Event>)
where
    F: Fn(&EventId) -> bool,
{
    if is_local_signer {
        return (events, Vec::new());
    }
    let mut immediate: Vec<Event> = Vec::with_capacity(events.len());
    let mut wraps: Vec<Event> = Vec::new();
    for ev in events {
        if ev.kind == Kind::GiftWrap {
            wraps.push(ev);
        } else {
            immediate.push(ev);
        }
    }
    wraps.sort_compact_by_key(|e| std::cmp::Reverse(e.created_at));
    let mut deferred: Vec<Event> = Vec::new();
    let mut uncached_budget = cap;
    for ev in wraps {
        if is_cached(&ev.id) {
            immediate.push(ev);
        } else if uncached_budget > 0 {
            uncached_budget -= 1;
            immediate.push(ev);
        } else {
            deferred.push(ev);
        }
    }
    (immediate, deferred)
}

fn partition_wraps_for_signer_cap(
    events: Vec<Event>,
    owner: &str,
    is_local_signer: bool,
    cap: usize,
) -> (Vec<Event>, Vec<Event>) {
    if is_local_signer {
        return (events, Vec::new());
    }
    let owner_lower = owner.to_ascii_lowercase();
    let cache = get_gift_wrap_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    partition_wraps_for_signer_cap_with(events, false, cap, |id| {
        cache.peek(&(owner_lower.clone(), *id)).is_some()
    })
}

/// Lazily unwrap up to `limit` (bounded by [`DM_REMOTE_SIGNER_DB_UNWRAP_CAP`])
/// deferred remote-signer gift wraps on demand (e.g. when opening a thread or
/// requesting the next decrypted batch).
pub async fn unwrap_deferred_wraps_batch(limit: usize) -> usize {
    let _guard = INIT_DMS_LOCK.lock().await;
    let session_gen = auth_store::session_generation();
    let Some(pubkey_str) = auth_store::get_pubkey() else {
        return 0;
    };
    let Ok(pubkey) = PublicKey::parse(&pubkey_str) else {
        return 0;
    };
    let our_hex = pubkey.to_hex();
    hydrate_unwrap_index_for_owner(&our_hex);
    let batch = take_deferred_remote_wraps(limit.clamp(1, DM_REMOTE_SIGNER_DB_UNWRAP_CAP));
    if batch.is_empty() {
        return 0;
    }
    let added = ingest_dm_events_batch(batch, &our_hex, session_gen).await;
    if !auth_store::session_current(session_gen) {
        return added;
    }
    let remaining_deferred = deferred_remote_wrap_count();
    if remaining_deferred > 0 {
        *DM_HAS_MORE_HISTORY.write() = true;
    }
    if added == 0 {
        bump_conversations_revision();
    }
    added
}

const SEEN_DM_WRAP_IDS_CAPACITY: usize = 32_768;

struct BoundedDmSeenSet(lru::LruCache<EventId, ()>);

impl BoundedDmSeenSet {
    fn new(cap: usize) -> Self {
        Self(lru::LruCache::new(
            std::num::NonZeroUsize::new(cap).expect("non-zero LRU capacity"),
        ))
    }

    fn insert(&mut self, id: EventId) -> bool {
        self.0.put(id, ()).is_none()
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

/// Seen DM event IDs (NIP-17 kind-1059 wraps and NIP-04 kind-4 messages) for
/// deduplicating backward pagination pages across NIP-59's 48-hour timestamp
/// randomization window. Bounded LRU so long-running sessions stay O(1) memory.
static SEEN_DM_WRAP_IDS: std::sync::LazyLock<Mutex<BoundedDmSeenSet>> =
    std::sync::LazyLock::new(|| Mutex::new(BoundedDmSeenSet::new(SEEN_DM_WRAP_IDS_CAPACITY)));

/// Oldest legacy NIP-04 kind-4 DM timestamp seen so far in this session,
/// enabling `load_older_dms` to paginate legacy NIP-04 history alongside NIP-17.
static OLDEST_NIP04_TS: std::sync::LazyLock<Mutex<Option<u64>>> =
    std::sync::LazyLock::new(|| Mutex::new(None));

pub(super) fn clear_seen_dm_wraps() {
    SEEN_DM_WRAP_IDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    *OLDEST_NIP04_TS.lock().unwrap_or_else(|e| e.into_inner()) = None;
    DEFERRED_REMOTE_WRAPS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

const DM_OLDER_PAGE_LIMIT: usize = 200;

/// Compute the fetch `since` cursor for DM sync.
///
/// Only consults the `"dms:live"` EOSE cursor when a full history sync has
/// already completed (`last_sync > 0`); before the first sync completes,
/// always returns `Timestamp::from(0)` so full history is fetched even if a
/// live subscription EOSE'd first.
pub(crate) fn compute_dm_sync_since(last_sync: Timestamp, live_cursor: Option<u64>) -> Timestamp {
    if last_sync.as_secs() == 0 {
        return Timestamp::from(0);
    }
    let mut effective = last_sync;
    if let Some(cursor_secs) = live_cursor {
        let cursor_ts = Timestamp::from(cursor_secs);
        if cursor_ts > effective {
            effective = cursor_ts;
        }
    }
    dm_fetch_since(effective)
}

/// Single-flight boot/mount helper: ensures an initial full DM sync completes
/// once per session without double-fetching when `watchers.rs` and `/dms`
/// mount concurrently.
pub async fn ensure_dms_synced() -> Result<(), String> {
    let _guard = INIT_DMS_LOCK.lock().await;
    if has_synced() {
        return Ok(());
    }
    init_dms_inner().await
}

/// Initialize or manually refresh DMs by fetching conversations from relays.
pub async fn init_dms() -> Result<(), String> {
    let _guard = INIT_DMS_LOCK.lock().await;
    init_dms_inner().await
}

/// Collect own NIP-65 write/outbox relay URLs for scoped NIP-04 `authors: [me]`
/// queries (falling back to DM relays when no NIP-65 write list exists).
fn nip04_outbox_relay_urls(dm_relays: &[String]) -> Vec<String> {
    let mut urls: Vec<String> = crate::stores::relay::nip65::USER_RELAY_METADATA
        .peek()
        .as_ref()
        .map(|meta| {
            meta.relays
                .iter()
                .filter(|r| r.write)
                .map(|r| r.url.clone())
                .collect()
        })
        .unwrap_or_default();
    if urls.is_empty() {
        urls = dm_relays.to_vec();
    }
    urls.sort();
    urls.dedup();
    urls
}

struct RelayCursorPageUpdate<'a> {
    relay_url: &'a str,
    protocol: DmHistoryProtocol,
    requested_until: Option<u64>,
    page_events: usize,
    page_oldest_ts: Option<u64>,
    page_limit: usize,
    outcome: &'a nostr_client::fetching::RelayPageOutcome,
}

fn upsert_relay_cursor(
    cursors: &mut Vec<DmRelayHistoryCursor>,
    update: RelayCursorPageUpdate<'_>,
) {
    let RelayCursorPageUpdate {
        relay_url,
        protocol,
        requested_until,
        page_events,
        page_oldest_ts,
        page_limit,
        outcome,
    } = update;
    let existing = cursors
        .iter_mut()
        .find(|c| c.relay_url.eq_ignore_ascii_case(relay_url) && c.protocol == protocol);
    let cursor = if let Some(c) = existing {
        c
    } else {
        cursors.push(DmRelayHistoryCursor {
            relay_url: relay_url.to_string(),
            protocol,
            requested_until: None,
            reached_until: None,
            done: false,
            stalled: false,
            last_error: None,
            events_fetched: 0,
        });
        cursors.last_mut().unwrap()
    };

    cursor.requested_until = requested_until;
    cursor.events_fetched = cursor.events_fetched.saturating_add(page_events);
    match outcome {
        nostr_client::fetching::RelayPageOutcome::Eose => {
            cursor.stalled = false;
            cursor.last_error = None;
            if let Some(ts) = page_oldest_ts {
                cursor.reached_until = Some(cursor.reached_until.map_or(ts, |prev| prev.min(ts)));
            }
            if page_events == 0 {
                cursor.done = true;
            } else if requested_until.is_some() && page_events < page_limit / 4 {
                // Sparse backward page with clean EOSE — still allow one further step
                // only if timestamps moved strictly earlier; otherwise mark reached.
                if let (Some(req_ts), Some(got_ts)) = (requested_until, page_oldest_ts)
                    && got_ts >= req_ts
                {
                    cursor.done = true;
                }
            }
        }
        nostr_client::fetching::RelayPageOutcome::Closed(msg) => {
            cursor.stalled = true;
            cursor.last_error = Some(msg.clone());
        }
        nostr_client::fetching::RelayPageOutcome::Timeout => {
            cursor.stalled = true;
            cursor.last_error = Some("Timed out waiting for EOSE".to_string());
        }
        nostr_client::fetching::RelayPageOutcome::Disconnected => {
            cursor.stalled = true;
            cursor.last_error = Some("Relay disconnected".to_string());
        }
    }
}

/// Frame-0 local DB hydration so cached NIP-17 / NIP-04 conversations paint
/// instantaneously before network fetches complete. Bounds uncached gift-wrap
/// unwraps on remote signers (NIP-07/46/55) to avoid approval popup storms.
async fn hydrate_dms_from_local_db(
    client: &nostr_sdk::client::Client,
    pubkey: PublicKey,
    our_hex: &str,
    session_gen: u64,
) {
    hydrate_unwrap_index_for_owner(our_hex);
    let db_nip17 = Filter::new().kind(Kind::GiftWrap).pubkey(pubkey).limit(200);
    let db_nip04_in = Filter::new()
        .kind(Kind::EncryptedDirectMessage)
        .pubkey(pubkey)
        .limit(100);
    let db_nip04_out = Filter::new()
        .kind(Kind::EncryptedDirectMessage)
        .author(pubkey)
        .limit(100);
    let (r17, r04_in, r04_out) = tokio::join!(
        nostr_client::query_db_with_client(client, db_nip17),
        nostr_client::query_db_with_client(client, db_nip04_in),
        nostr_client::query_db_with_client(client, db_nip04_out),
    );
    if !auth_store::session_current(session_gen) {
        return;
    }

    let mut local_all: Vec<Event> = r17.unwrap_or_default();
    if let Ok(evs) = r04_in {
        local_all.extend(evs);
    }
    if let Ok(evs) = r04_out {
        local_all.extend(evs);
    }
    let is_local_signer = crate::stores::signer::is_active_signer_local();
    let (local_events, deferred_wraps) = partition_wraps_for_signer_cap(
        local_all,
        our_hex,
        is_local_signer,
        DM_REMOTE_SIGNER_DB_UNWRAP_CAP,
    );
    if !deferred_wraps.is_empty() {
        {
            let mut seen = SEEN_DM_WRAP_IDS.lock().unwrap_or_else(|e| e.into_inner());
            for ev in &deferred_wraps {
                seen.insert(ev.id);
            }
        }
        queue_deferred_remote_wraps(deferred_wraps);
    }

    if !local_events.is_empty() {
        {
            let mut seen = SEEN_DM_WRAP_IDS.lock().unwrap_or_else(|e| e.into_inner());
            for ev in &local_events {
                seen.insert(ev.id);
            }
        }
        let _ = ingest_dm_events_batch(local_events, our_hex, session_gen).await;
    }
}

async fn init_dms_inner() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    log::info!("Loading DMs for {}", pubkey_str);
    let our_hex = pubkey.to_hex();
    hydrate_unwrap_index_for_owner(&our_hex);

    if read_state_is_empty() {
        load_read_state(&pubkey_str);
    }

    // Frame-0 local DB hydration BEFORE waiting on slow network relays.
    let needs_initial_db_hydrate = *LAST_DM_SYNC.resolve().data().peek() == Timestamp::from(0);
    if needs_initial_db_hydrate
        && let Some(early_client) = nostr_client::get_client()
    {
        hydrate_dms_from_local_db(&early_client, pubkey, &our_hex, session_gen).await;
        if !auth_store::session_current(session_gen) {
            return Ok(());
        }
    }

    crate::stores::relay::wait_for_user_relays(
        std::time::Duration::from_secs(5),
        "init_dms",
    )
    .await;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    // Resolve `NOSTR_CLIENT` AFTER `wait_for_user_relays` so login client
    // rebuilds are already swapped in before querying DM relays.
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    if read_state_is_empty() {
        load_read_state(&pubkey_str);
    }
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
    // Capture the sync start watermark BEFORE issuing relay fetches so messages
    // arriving during slow NIP-59 unwrapping are never skipped by the next sync.
    let sync_started_at = Timestamp::from(crate::platform::timestamp::now_secs());
    let last_sync = *LAST_DM_SYNC.resolve().data().peek();
    let dm_relay_urls: Vec<nostr::types::url::RelayUrl> = dm_relays
        .iter()
        .filter_map(|u| nostr::types::url::RelayUrl::parse(u).ok())
        .collect();
    let dm_relay_set: std::collections::HashSet<nostr::types::url::RelayUrl> =
        dm_relay_urls.iter().cloned().collect();
    let live_cursor = if last_sync.as_secs() > 0 {
        crate::stores::subscription_coordinator::holder_since_for_relays("dms:live", &dm_relay_set)
    } else {
        None
    };
    let since = compute_dm_sync_since(last_sync, live_cursor);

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

    // Scoped NIP-04 targeting: `#p: [me]` on DM inbox relays, `authors: [me]` on
    // own write/outbox relays (avoiding redundant queries on every relay).
    let outbox_urls: Vec<nostr::types::url::RelayUrl> = nip04_outbox_relay_urls(&dm_relays)
        .iter()
        .filter_map(|u| nostr::types::url::RelayUrl::parse(u).ok())
        .collect();

    let nip17_targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> = dm_relay_urls
        .iter()
        .map(|u| (u.clone(), vec![nip17_all.clone()]))
        .collect();
    let nip04_in_targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> = dm_relay_urls
        .iter()
        .map(|u| (u.clone(), vec![received_nip04.clone()]))
        .collect();
    let nip04_out_targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> = outbox_urls
        .iter()
        .map(|u| (u.clone(), vec![sent_nip04.clone()]))
        .collect();

    let (nip04_in_report, nip04_out_report, nip17_report) = tokio::join!(
        nostr_client::fetching::fetch_events_per_relay_report(
            &client,
            nip04_in_targets,
            Duration::from_secs(10),
        ),
        nostr_client::fetching::fetch_events_per_relay_report(
            &client,
            nip04_out_targets,
            Duration::from_secs(10),
        ),
        nostr_client::fetching::fetch_events_per_relay_report(
            &client,
            nip17_targets,
            Duration::from_secs(10),
        ),
    );
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }

    let mut cursors = DM_RELAY_HISTORY.peek().clone();
    for r in &nip17_report.relays {
        upsert_relay_cursor(
            &mut cursors,
            RelayCursorPageUpdate {
                relay_url: r.relay_url.as_str(),
                protocol: DmHistoryProtocol::Nip17,
                requested_until: None,
                page_events: r.events.len(),
                page_oldest_ts: r.oldest_ts,
                page_limit: 300,
                outcome: &r.outcome,
            },
        );
    }
    for r in &nip04_in_report.relays {
        upsert_relay_cursor(
            &mut cursors,
            RelayCursorPageUpdate {
                relay_url: r.relay_url.as_str(),
                protocol: DmHistoryProtocol::Nip04Inbox,
                requested_until: None,
                page_events: r.events.len(),
                page_oldest_ts: r.oldest_ts,
                page_limit: 200,
                outcome: &r.outcome,
            },
        );
    }
    for r in &nip04_out_report.relays {
        upsert_relay_cursor(
            &mut cursors,
            RelayCursorPageUpdate {
                relay_url: r.relay_url.as_str(),
                protocol: DmHistoryProtocol::Nip04Outbox,
                requested_until: None,
                page_events: r.events.len(),
                page_oldest_ts: r.oldest_ts,
                page_limit: 200,
                outcome: &r.outcome,
            },
        );
    }
    *DM_RELAY_HISTORY.write() = cursors.clone();

    let mut all_messages = Vec::new();
    let mut nip04_min_ts: Option<u64> = None;
    let nip04_events = {
        let mut combined = nip04_in_report.all_events_deduped();
        combined.extend(nip04_out_report.all_events_deduped());
        combined
    };
    if !nip04_events.is_empty() {
        log::info!("Fetched {} NIP-04 DMs", nip04_events.len());
        let mut seen = SEEN_DM_WRAP_IDS.lock().unwrap_or_else(|e| e.into_inner());
        for ev in &nip04_events {
            seen.insert(ev.id);
            let ts = ev.created_at.as_secs();
            nip04_min_ts = Some(nip04_min_ts.map_or(ts, |m| m.min(ts)));
        }
        all_messages.extend(nip04_events);
    }
    if let Some(ts) = nip04_min_ts {
        let mut oldest = OLDEST_NIP04_TS.lock().unwrap_or_else(|e| e.into_inner());
        *oldest = Some(oldest.map_or(ts, |existing| existing.min(ts)));
    }

    let nip17_events = nip17_report.all_events_deduped();
    let nip17_ok = nip17_report.any_eose() || !nip17_events.is_empty();
    if nip17_ok {
        log::info!(
            "Fetched {} NIP-17 DMs (gift wraps - both received and sent)",
            nip17_events.len()
        );
        let min_wrap_ts = nip17_events.iter().map(|e| e.created_at.as_secs()).min();
        {
            let mut seen = SEEN_DM_WRAP_IDS.lock().unwrap_or_else(|e| e.into_inner());
            for ev in &nip17_events {
                seen.insert(ev.id);
            }
        }
        if let Some(ts) = min_wrap_ts {
            let merged_oldest = DM_OLDEST_WRAP_TS
                .peek()
                .map_or(ts, |existing| existing.min(ts));
            *DM_OLDEST_WRAP_TS.write() = Some(merged_oldest);
        }
        let any_can_page = cursors.iter().any(|c| !c.done && !c.stalled && c.reached_until.is_some());
        if last_sync.as_secs() == 0 {
            *DM_HAS_MORE_HISTORY.write() =
                any_can_page || !nip17_events.is_empty() || nip04_min_ts.is_some();
        }
        all_messages.extend(nip17_events);
    } else {
        log::error!("Failed to fetch NIP-17 DMs from any inbox relay");
    }

    log::info!("Loaded {} total DM events", all_messages.len());
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    let is_local_signer = crate::stores::signer::is_active_signer_local();
    let (immediate_messages, deferred_wraps) = partition_wraps_for_signer_cap(
        all_messages,
        &our_hex,
        is_local_signer,
        DM_REMOTE_SIGNER_DB_UNWRAP_CAP,
    );
    if !deferred_wraps.is_empty() {
        log::info!(
            "Deferred {} uncached NIP-17 wrap(s) on remote signer to prevent prompt storm",
            deferred_wraps.len()
        );
        queue_deferred_remote_wraps(deferred_wraps);
        *DM_HAS_MORE_HISTORY.write() = true;
    }
    let _added = ingest_dm_events_batch(immediate_messages, &our_hex, session_gen).await;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    // Only advance `LAST_DM_SYNC` when at least one NIP-17 inbox relay responded
    // cleanly — advancing on total failure would skip history on subsequent syncs.
    if nip17_ok {
        *LAST_DM_SYNC.resolve().data().write() = sync_started_at;
    } else if last_sync.as_secs() == 0 {
        return Err("Failed to fetch NIP-17 DM inbox relays".to_string());
    }
    Ok(())
}

/// Explicitly fetch an older page of NIP-17 kind-1059 gift wraps and legacy
/// NIP-04 messages using per-relay backward cursors (`until` per relay so one
/// slow or auth-walled relay never stalls paging on healthy relays).
pub async fn load_older_dms() -> Result<usize, String> {
    let _guard = INIT_DMS_LOCK.lock().await;
    let session_gen = auth_store::session_generation();
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let our_hex = pubkey.to_hex();
    hydrate_unwrap_index_for_owner(&our_hex);

    // Drain any deferred remote-signer wraps first (bounded to
    // `DM_REMOTE_SIGNER_DB_UNWRAP_CAP`) before querying relays for even older wraps.
    let is_local_signer = crate::stores::signer::is_active_signer_local();
    if !is_local_signer {
        let deferred_batch = take_deferred_remote_wraps(DM_REMOTE_SIGNER_DB_UNWRAP_CAP);
        if !deferred_batch.is_empty() {
            let added = ingest_dm_events_batch(deferred_batch, &our_hex, session_gen).await;
            if !auth_store::session_current(session_gen) {
                return Ok(0);
            }
            let cursors = DM_RELAY_HISTORY.peek();
            let relays_have_more = cursors
                .iter()
                .any(|c| !c.done && !c.stalled && c.reached_until.is_some_and(|t| t > 0));
            *DM_HAS_MORE_HISTORY.write() = relays_have_more || deferred_remote_wrap_count() > 0;
            if added == 0 {
                bump_conversations_revision();
            }
            return Ok(added);
        }
    }

    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let dm_relays = relay::specialty::ensure_dm_relays_connected(&client).await;
    if !auth_store::session_current(session_gen) {
        return Ok(0);
    }
    if dm_relays.is_empty() {
        return Err("No DM relays could be connected".to_string());
    }

    let mut cursors = DM_RELAY_HISTORY.peek().clone();
    let global_oldest_wrap = (*DM_OLDEST_WRAP_TS.peek()).filter(|&ts| ts > 0);
    let global_oldest_nip04 = (*OLDEST_NIP04_TS.lock().unwrap_or_else(|e| e.into_inner()))
        .filter(|&ts| ts > 0);

    let mut nip17_targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> = Vec::new();
    let mut nip17_req_until: HashMap<String, u64> = HashMap::new();
    let mut nip04_in_targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> = Vec::new();
    let mut nip04_in_req_until: HashMap<String, u64> = HashMap::new();
    let mut nip04_out_targets: Vec<(nostr::types::url::RelayUrl, Vec<Filter>)> = Vec::new();
    let mut nip04_out_req_until: HashMap<String, u64> = HashMap::new();

    for c in &cursors {
        if c.done {
            continue;
        }
        let Ok(url) = nostr::types::url::RelayUrl::parse(&c.relay_url) else {
            continue;
        };
        match c.protocol {
            DmHistoryProtocol::Nip17 => {
                if let Some(until_ts) = c.reached_until.or(global_oldest_wrap).filter(|&t| t > 0) {
                    nip17_req_until.insert(c.relay_url.clone(), until_ts);
                    nip17_targets.push((
                        url,
                        vec![
                            Filter::new()
                                .kind(Kind::GiftWrap)
                                .pubkey(pubkey)
                                .until(Timestamp::from(until_ts))
                                .limit(DM_OLDER_PAGE_LIMIT),
                        ],
                    ));
                }
            }
            DmHistoryProtocol::Nip04Inbox => {
                if let Some(until_ts) = c.reached_until.or(global_oldest_nip04).filter(|&t| t > 0) {
                    nip04_in_req_until.insert(c.relay_url.clone(), until_ts);
                    nip04_in_targets.push((
                        url,
                        vec![
                            Filter::new()
                                .kind(Kind::EncryptedDirectMessage)
                                .pubkey(pubkey)
                                .until(Timestamp::from(until_ts))
                                .limit(100),
                        ],
                    ));
                }
            }
            DmHistoryProtocol::Nip04Outbox => {
                if let Some(until_ts) = c.reached_until.or(global_oldest_nip04).filter(|&t| t > 0) {
                    nip04_out_req_until.insert(c.relay_url.clone(), until_ts);
                    nip04_out_targets.push((
                        url,
                        vec![
                            Filter::new()
                                .kind(Kind::EncryptedDirectMessage)
                                .author(pubkey)
                                .until(Timestamp::from(until_ts))
                                .limit(100),
                        ],
                    ));
                }
            }
        }
    }

    // Fallback when cursors were not populated yet (e.g. cold DB hydration before sync).
    if nip17_targets.is_empty()
        && let Some(oldest_ts) = global_oldest_wrap
    {
        for raw in &dm_relays {
            if let Ok(url) = nostr::types::url::RelayUrl::parse(raw) {
                nip17_req_until.insert(url.as_str().to_string(), oldest_ts);
                nip17_targets.push((
                    url,
                    vec![
                        Filter::new()
                            .kind(Kind::GiftWrap)
                            .pubkey(pubkey)
                            .until(Timestamp::from(oldest_ts))
                            .limit(DM_OLDER_PAGE_LIMIT),
                    ],
                ));
            }
        }
    }

    if nip17_targets.is_empty() && nip04_in_targets.is_empty() && nip04_out_targets.is_empty() {
        *DM_HAS_MORE_HISTORY.write() = false;
        return Ok(0);
    }

    let (nip17_report, nip04_in_report, nip04_out_report) = tokio::join!(
        nostr_client::fetching::fetch_events_per_relay_report(
            &client,
            nip17_targets,
            Duration::from_secs(10),
        ),
        nostr_client::fetching::fetch_events_per_relay_report(
            &client,
            nip04_in_targets,
            Duration::from_secs(10),
        ),
        nostr_client::fetching::fetch_events_per_relay_report(
            &client,
            nip04_out_targets,
            Duration::from_secs(10),
        ),
    );
    if !auth_store::session_current(session_gen) {
        return Ok(0);
    }

    let mut unseen_events: Vec<Event> = Vec::new();
    let mut next_global_wrap = global_oldest_wrap;
    let mut next_global_nip04 = global_oldest_nip04;

    {
        let mut seen = SEEN_DM_WRAP_IDS.lock().unwrap_or_else(|e| e.into_inner());
        for r in &nip17_report.relays {
            let req_ts = nip17_req_until.get(r.relay_url.as_str()).copied();
            let mut new_for_relay = 0usize;
            for ev in &r.events {
                if seen.insert(ev.id) {
                    new_for_relay += 1;
                    unseen_events.push(ev.clone());
                }
            }
            let effective_oldest = match (req_ts, r.oldest_ts) {
                (Some(req), Some(got)) if got < req => Some(got),
                (Some(req), Some(_)) if new_for_relay > 0 || r.events.len() >= DM_OLDER_PAGE_LIMIT => {
                    Some(req.saturating_sub(1))
                }
                (_, got) => got,
            };
            if let Some(ts) = effective_oldest {
                next_global_wrap = Some(next_global_wrap.map_or(ts, |cur| cur.min(ts)));
            }
            let effective_count = if new_for_relay == 0 && r.events.len() < DM_OLDER_PAGE_LIMIT {
                0
            } else {
                r.events.len()
            };
            upsert_relay_cursor(
                &mut cursors,
                RelayCursorPageUpdate {
                    relay_url: r.relay_url.as_str(),
                    protocol: DmHistoryProtocol::Nip17,
                    requested_until: req_ts,
                    page_events: effective_count,
                    page_oldest_ts: effective_oldest,
                    page_limit: DM_OLDER_PAGE_LIMIT,
                    outcome: &r.outcome,
                },
            );
        }

        for (report, proto, req_map) in [
            (&nip04_in_report, DmHistoryProtocol::Nip04Inbox, &nip04_in_req_until),
            (&nip04_out_report, DmHistoryProtocol::Nip04Outbox, &nip04_out_req_until),
        ] {
            for r in &report.relays {
                let req_ts = req_map.get(r.relay_url.as_str()).copied();
                let mut new_for_relay = 0usize;
                for ev in &r.events {
                    if seen.insert(ev.id) {
                        new_for_relay += 1;
                        unseen_events.push(ev.clone());
                    }
                }
                let effective_oldest = match (req_ts, r.oldest_ts) {
                    (Some(req), Some(got)) if got < req => Some(got),
                    (Some(req), Some(_)) if new_for_relay > 0 => Some(req.saturating_sub(1)),
                    (_, got) => got,
                };
                if let Some(ts) = effective_oldest {
                    next_global_nip04 = Some(next_global_nip04.map_or(ts, |cur| cur.min(ts)));
                }
                upsert_relay_cursor(
                    &mut cursors,
                    RelayCursorPageUpdate {
                        relay_url: r.relay_url.as_str(),
                        protocol: proto,
                        requested_until: req_ts,
                        page_events: new_for_relay,
                        page_oldest_ts: effective_oldest,
                        page_limit: 100,
                        outcome: &r.outcome,
                    },
                );
            }
        }
    }

    *DM_RELAY_HISTORY.write() = cursors.clone();
    *DM_OLDEST_WRAP_TS.write() = next_global_wrap;
    *OLDEST_NIP04_TS.lock().unwrap_or_else(|e| e.into_inner()) = next_global_nip04;
    let has_more = cursors
        .iter()
        .any(|c| !c.done && !c.stalled && c.reached_until.is_some_and(|t| t > 0));

    if unseen_events.is_empty() {
        *DM_HAS_MORE_HISTORY.write() = has_more || deferred_remote_wrap_count() > 0;
        return Ok(0);
    }

    let (immediate_events, deferred_wraps) = partition_wraps_for_signer_cap(
        unseen_events,
        &our_hex,
        is_local_signer,
        DM_REMOTE_SIGNER_DB_UNWRAP_CAP,
    );
    if !deferred_wraps.is_empty() {
        queue_deferred_remote_wraps(deferred_wraps);
    }
    *DM_HAS_MORE_HISTORY.write() = has_more || deferred_remote_wrap_count() > 0;

    let added = ingest_dm_events_batch(immediate_events, &our_hex, session_gen).await;
    Ok(added)
}

async fn ingest_dm_events_batch(
    all_messages: Vec<Event>,
    our_hex: &str,
    session_gen: u64,
) -> usize {
    let gift_signer = crate::stores::signer::get_signer().map(|s| s.as_nostr_signer());

    // Unwrap into local batch vectors instead of cloning `CONVERSATIONS`
    // beforehand, then merge into the LIVE `CONVERSATIONS` map under a single
    // synchronous write guard so concurrent optimistic sends and live DMs
    // arriving during async unwrapping are never overwritten.
    let mut batch_messages: Vec<(String, Vec<String>, Option<String>, ConversationMessage)> =
        Vec::new();
    let mut batch_reactions: Vec<(String, Vec<String>, EventId, DmReaction)> = Vec::new();
    type BatchDeletion = (Option<String>, Vec<String>, PublicKey, Vec<EventId>);
    let mut batch_deletions: Vec<BatchDeletion> = Vec::new();

    for msg in all_messages {
        if !auth_store::session_current(session_gen) {
            return 0;
        }
        if msg.kind == Kind::GiftWrap {
            let Some(ref signer) = gift_signer else {
                log::error!("Failed to unwrap gift wrap: no signer available");
                continue;
            };
            match unwrap_gift_wrap_cached_with_raw(&**signer, &msg).await {
                Ok(raw) => {
                    if !auth_store::session_current(session_gen) {
                        return 0;
                    }
                    match classify_unwrapped_gift_wrap(msg, raw, our_hex) {
                        ClassifiedGiftWrap::RoutedElsewhere => {}
                        ClassifiedGiftWrap::Deletion {
                            convo_key,
                            participants,
                            deleter,
                            target_ids,
                        } => {
                            batch_deletions.push((convo_key, participants, deleter, target_ids));
                        }
                        ClassifiedGiftWrap::Reaction {
                            convo_key,
                            participants,
                            target_id,
                            reaction,
                        } => {
                            batch_reactions.push((convo_key, participants, target_id, reaction));
                        }
                        ClassifiedGiftWrap::Message {
                            convo_key,
                            participants,
                            subject,
                            msg,
                        } => {
                            batch_messages.push((convo_key, participants, subject, *msg));
                        }
                    }
                }
                Err(e) => {
                    log::error!("Failed to unwrap gift wrap: {}", e);
                    continue;
                }
            }
        } else if msg.kind == Kind::EncryptedDirectMessage {
            let candidate = ConversationMessage::Nip04 { event: msg };
            if candidate.is_expired() {
                continue;
            }
            let ConversationMessage::Nip04 { event: msg } = candidate else {
                unreachable!();
            };
            let Some(raw_other) = determine_partner_pubkey(&msg, our_hex, None) else {
                continue;
            };
            let other_pubkey = PublicKey::parse(&raw_other)
                .map(|p| p.to_hex())
                .unwrap_or(raw_other);
            let conversation_msg = ConversationMessage::Nip04 { event: msg };
            batch_messages.push((
                other_pubkey.clone(),
                vec![other_pubkey],
                None,
                conversation_msg,
            ));
        }
    }
    if !auth_store::session_current(session_gen) {
        return 0;
    }
    let mut last_read_map = DM_LAST_READ.resolve().snapshot_entries();
    let read_store = DM_LAST_READ.resolve();
    let active_key = ACTIVE_DM_CONVERSATION.peek().clone();
    let now = crate::platform::timestamp::now_secs();
    let max_ts = now.saturating_add(MAX_CURSOR_FUTURE_SKEW_SECS);
    let mut newly_added = 0usize;
    let convo_store = CONVERSATIONS.resolve();
    let mut touched: HashMap<String, Conversation> = HashMap::new();
    let mut removed_decrypted_by_convo: HashMap<String, Vec<EventId>> = HashMap::new();

    // Apply deletion tombstones FIRST so out-of-order messages/reactions in
    // this same batch are dropped cleanly and already-loaded targets are pruned.
    let mut untagged_deletions: Vec<(PublicKey, Vec<EventId>)> = Vec::new();
    for (convo_key_opt, participants, deleter, target_ids) in batch_deletions {
        if let Some(convo_key) = convo_key_opt {
            let convo = touched.entry(convo_key.clone()).or_insert_with(|| {
                convo_store
                    .peek_entry(&convo_key)
                    .unwrap_or_else(|| Conversation::new_for_key(convo_key.clone(), participants, None))
            });
            let removed = convo.apply_deletions_in_place(deleter, &target_ids);
            if !removed.is_empty() {
                removed_decrypted_by_convo
                    .entry(convo_key)
                    .or_default()
                    .extend(removed);
            }
        } else {
            untagged_deletions.push((deleter, target_ids));
        }
    }

    for (convo_key, participants, target_id, reaction) in batch_reactions {
        let convo = touched.entry(convo_key.clone()).or_insert_with(|| {
            convo_store
                .peek_entry(&convo_key)
                .unwrap_or_else(|| Conversation::new_for_key(convo_key, participants, None))
        });
        let _ = convo.apply_reaction_in_place(target_id, reaction, max_ts);
    }
    for (convo_key, participants, subject, msg) in batch_messages {
        let clamped_msg_ts = msg.created_at().as_secs().min(max_ts);
        let convo = touched.entry(convo_key.clone()).or_insert_with(|| {
            convo_store
                .peek_entry(&convo_key)
                .unwrap_or_else(|| Conversation::new_for_key(convo_key, participants, subject.clone()))
        });
        if convo.is_rumor_deleted_by(&msg.id(), &msg.sender()) {
            continue;
        }
        if subject.is_some() && clamped_msg_ts >= convo.subject_updated_at {
            convo.subject = subject;
            convo.subject_updated_at = clamped_msg_ts;
        }
        if !convo.messages.iter().any(|existing| existing.id() == msg.id()) {
            convo.messages.push(msg);
            newly_added += 1;
        }
    }

    // Apply any `p`-tagless external `kind:5` deletions across both `touched`
    // and previously loaded conversations.
    if !untagged_deletions.is_empty() {
        let existing_keys: Vec<String> = convo_store
            .snapshot_entries()
            .into_keys()
            .filter(|k| !touched.contains_key(k))
            .collect();
        for (deleter, target_ids) in untagged_deletions {
            let mut matched_any = false;
            for (key, convo) in touched.iter_mut() {
                let has_target = target_ids.iter().any(|tid| {
                    convo
                        .messages
                        .iter()
                        .any(|m| m.id() == *tid && m.sender() == deleter)
                        || convo.reactions.values().any(|list| {
                            list.iter()
                                .any(|r| r.rumor_id == *tid && r.sender == deleter)
                        })
                });
                if has_target {
                    matched_any = true;
                    let removed = convo.apply_deletions_in_place(deleter, &target_ids);
                    if !removed.is_empty() {
                        removed_decrypted_by_convo
                            .entry(key.clone())
                            .or_default()
                            .extend(removed);
                    }
                }
            }
            for key in &existing_keys {
                if let Some(mut convo) = convo_store.peek_entry(key) {
                    let has_target = target_ids.iter().any(|tid| {
                        convo
                            .messages
                            .iter()
                            .any(|m| m.id() == *tid && m.sender() == deleter)
                            || convo.reactions.values().any(|list| {
                                list.iter()
                                    .any(|r| r.rumor_id == *tid && r.sender == deleter)
                            })
                    });
                    if has_target {
                        matched_any = true;
                        let removed = convo.apply_deletions_in_place(deleter, &target_ids);
                        if !removed.is_empty() {
                            removed_decrypted_by_convo
                                .entry(key.clone())
                                .or_default()
                                .extend(removed);
                        }
                        touched.insert(key.clone(), convo);
                    }
                }
            }
            if !matched_any {
                let deleter_hex = deleter.to_hex();
                if !deleter_hex.eq_ignore_ascii_case(our_hex) {
                    let convo = touched.entry(deleter_hex.clone()).or_insert_with(|| {
                        convo_store.peek_entry(&deleter_hex).unwrap_or_else(|| {
                            Conversation::new_for_key(
                                deleter_hex.clone(),
                                vec![deleter_hex.clone()],
                                None,
                            )
                        })
                    });
                    let _ = convo.apply_deletions_in_place(deleter, &target_ids);
                }
            }
        }
    }

    let any_touched = !touched.is_empty();
    let mut read_state_changed = false;
    for (key, mut conversation) in touched {
        conversation.messages.retain(|m| !m.is_expired());
        conversation.messages.sort_compact_by_key(|a| a.created_at());
        let is_active = active_key.as_deref() == Some(conversation.pubkey.as_str());
        if let Some(advanced_ts) =
            self_authored_read_cursor_advance(&conversation, our_hex, max_ts)
        {
            let prev = last_read_map.get(&conversation.pubkey).copied().unwrap_or(0);
            if advanced_ts > prev {
                read_store.insert_entry(conversation.pubkey.clone(), advanced_ts);
                last_read_map.insert(conversation.pubkey.clone(), advanced_ts);
                read_state_changed = true;
            }
        }
        if is_active {
            conversation.unread_count = 0;
        } else {
            let last_read = last_read_map.get(&conversation.pubkey).copied().unwrap_or(0);
            conversation.unread_count =
                compute_unread_for_messages(&conversation.messages, our_hex, last_read);
        }
        convo_store.insert_entry(key, conversation);
    }
    for (convo_key, removed_ids) in removed_decrypted_by_convo {
        prune_decrypted_messages(&convo_key, &removed_ids);
    }
    if read_state_changed {
        super::groups::persist_read_state(&read_store.snapshot_entries());
    }
    if any_touched {
        bump_conversations_revision();
    }
    if newly_added > 0 || any_touched {
        persist_unwrap_index_for_owner(our_hex);
    }
    let total_conversations = convo_store.snapshot_entries().len();
    log::info!(
        "Organized into {} conversations ({} new message(s))",
        total_conversations,
        newly_added
    );
    newly_added
}

/// Compute the highest clamped timestamp of a self-authored message in
/// `conversation` so batch sync advances `DM_LAST_READ` when the signed-in
/// user replied from another device (exempting note-to-self conversations).
fn self_authored_read_cursor_advance(
    conversation: &Conversation,
    our_hex: &str,
    max_ts: u64,
) -> Option<u64> {
    if our_hex.is_empty() || conversation.pubkey.eq_ignore_ascii_case(our_hex) {
        return None;
    }
    conversation
        .messages
        .iter()
        .filter(|m| m.sender().to_hex().eq_ignore_ascii_case(our_hex))
        .map(|m| m.created_at().as_secs().min(max_ts))
        .max()
}


#[cfg(test)]
mod upsert_tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    /// Run `f` with a Dioxus runtime and inside a scope: `GlobalSignal`
    /// access needs the runtime, and the tracked `Store` write inside
    /// `upsert_message` needs a current scope to subscribe.
    pub(super) fn with_root_scope(f: impl FnOnce()) {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(dioxus::core::ScopeId::ROOT, f);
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
            CONVERSATIONS.resolve().clear_entries();

            let partner = "63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a";
            upsert_message(nip04_message(), partner.to_string());

            let convo = CONVERSATIONS
                .resolve()
                .peek_entry(partner)
                .expect("conversation inserted");
            assert_eq!(convo.pubkey, partner);
            assert_eq!(convo.messages.len(), 1);

            CONVERSATIONS.resolve().clear_entries();
        });
    }

    #[test]
    fn upsert_deduplicates_by_event_id() {
        with_root_scope(|| {
            CONVERSATIONS.resolve().clear_entries();

            let partner = "63fe6318dc5856c02833f6cdd5dce7f8e6f1d47a9faf1e569e7a5bdf8b0b2c0a".to_string();
            let msg = nip04_message();
            upsert_message(msg.clone(), partner.clone());
            upsert_message(msg, partner.clone());

        assert_eq!(
            CONVERSATIONS
                .resolve()
                .peek_entry(&partner)
                .unwrap()
                .messages
                .len(),
            1
        );

        CONVERSATIONS.resolve().clear_entries();
    });
}

    #[test]
    fn partition_wraps_for_signer_cap_caps_uncached_remote_wraps_and_preserves_cached() {
        let keys = nostr::key::Keys::generate();
        let mut events = Vec::new();
        for i in 0..8u64 {
            let wrap = nostr::event::EventBuilder::new(Kind::GiftWrap, format!("cipher-{i}"))
                .custom_created_at(Timestamp::from(1_700_000_000 + i))
                .finalize(&keys)
                .unwrap();
            events.push(wrap);
        }
        // Mark the oldest wrap as already cached — it must pass through for free
        // without touching the process-wide LRU (avoids parallel test clear races).
        let cached_wrap_id = events[0].id;
        // Also include a NIP-04 event which must never be deferred.
        let nip04 = nostr::event::EventBuilder::new(Kind::EncryptedDirectMessage, "x?iv=AA==")
            .finalize(&keys)
            .unwrap();
        let nip04_id = nip04.id;
        events.push(nip04);

        let (immediate, deferred) =
            partition_wraps_for_signer_cap_with(events, false, 3, |id| *id == cached_wrap_id);
        // Immediate = 1 NIP-04 + 1 cached wrap + 3 newest uncached wraps = 5; deferred = 4.
        assert_eq!(immediate.len(), 5);
        assert_eq!(deferred.len(), 4);
        assert!(immediate.iter().any(|e| e.id == nip04_id));
        assert!(immediate.iter().any(|e| e.id == cached_wrap_id));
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

    #[test]
    fn batch_sync_self_authored_cursor_advance_clears_earlier_partner_unreads() {
        let me = Keys::generate();
        let bob = Keys::generate();
        let me_hex = me.public_key().to_hex();
        let bob_hex = bob.public_key().to_hex();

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

        let mut convo = Conversation::new_for_key(bob_hex.clone(), vec![bob_hex], None);
        convo.messages = vec![
            make_msg(&bob, 1_500),
            make_msg(&bob, 1_800),
            make_msg(&me, 2_000),
        ];

        // Self-authored message from another device advances cursor to 2_000 -> 0 unread.
        let advanced = self_authored_read_cursor_advance(&convo, &me_hex, 5_000);
        assert_eq!(advanced, Some(2_000));
        assert_eq!(
            compute_unread_for_messages(&convo.messages, &me_hex, advanced.unwrap()),
            0
        );

        // Partner reply after self message stays unread (1).
        convo.messages.push(make_msg(&bob, 2_100));
        assert_eq!(
            compute_unread_for_messages(&convo.messages, &me_hex, advanced.unwrap()),
            1
        );

        // Future-dated self message is clamped to `max_ts`.
        convo.messages.push(make_msg(&me, 99_999));
        assert_eq!(
            self_authored_read_cursor_advance(&convo, &me_hex, 5_000),
            Some(5_000)
        );

        // Note-to-self conversations must NOT auto-advance `DM_LAST_READ`.
        let mut self_convo = Conversation::new_for_key(me_hex.clone(), vec![me_hex.clone()], None);
        self_convo.messages = vec![make_msg(&me, 2_000)];
        assert_eq!(
            self_authored_read_cursor_advance(&self_convo, &me_hex, 5_000),
            None
        );
    }

    #[test]
    fn private_nip09_deletion_verifies_authorship_and_honors_out_of_order_tombstones() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let alice_hex = alice.public_key().to_hex();
        let bob_hex = bob.public_key().to_hex();

        let make_msg = |sender: &Keys, text: &str, ts: u64| {
            let mut rumor = EventBuilder::new(Kind::PrivateDirectMessage, text)
                .tags([Tag::public_key(bob.public_key()), Tag::public_key(alice.public_key())])
                .custom_created_at(Timestamp::from(ts))
                .finalize_unsigned(sender.public_key());
            rumor.ensure_id();
            let wrap = EventBuilder::new(Kind::GiftWrap, "wrap")
                .finalize(&Keys::generate())
                .unwrap();
            ConversationMessage::Nip17 {
                gift_wrap: wrap,
                rumor,
                sender: sender.public_key(),
            }
        };

        let alice_msg1 = make_msg(&alice, "first secret", 1_000);
        let alice_msg2 = make_msg(&alice, "out of order secret", 1_100);
        let bob_msg = make_msg(&bob, "bob message", 1_200);

        let mut convo = Conversation::new_for_key(bob_hex.clone(), vec![bob_hex.clone()], None);
        convo.messages.push(alice_msg1.clone());
        convo.messages.push(bob_msg.clone());

        // Forged deletion: Bob tries to delete Alice's message -> MUST NOT delete!
        let removed_forged = convo.apply_deletions_in_place(bob.public_key(), &[alice_msg1.id()]);
        assert!(removed_forged.is_empty());
        assert_eq!(convo.messages.len(), 2);
        assert!(
            !convo.is_rumor_deleted_by(&alice_msg1.id(), &alice.public_key()),
            "forged deletion by another pubkey must not tombstone author's rumor"
        );

        // Authentic deletion: Alice deletes her own message -> removed!
        let removed_real = convo.apply_deletions_in_place(alice.public_key(), &[alice_msg1.id()]);
        assert_eq!(removed_real, vec![alice_msg1.id()]);
        assert_eq!(convo.messages.len(), 1);
        assert_eq!(convo.messages[0].id(), bob_msg.id());
        assert!(convo.is_rumor_deleted_by(&alice_msg1.id(), &alice.public_key()));

        // Out-of-order deletion: Alice's kind:5 for `alice_msg2` arrives BEFORE `alice_msg2`
        let _ = convo.apply_deletions_in_place(alice.public_key(), &[alice_msg2.id()]);
        assert!(convo.is_rumor_deleted_by(&alice_msg2.id(), &alice.public_key()));
        // Verify classify_unwrapped_gift_wrap routes kind:5 deletion rumors properly
        let del_rumor = build_nip17_deletion_rumor(
            alice.public_key(),
            &[bob.public_key()],
            &[alice_msg2.id()],
            Some(Kind::PrivateDirectMessage),
            None,
        );
        let dummy_wrap = EventBuilder::new(Kind::GiftWrap, "w")
            .finalize(&Keys::generate())
            .unwrap();
        let raw = crate::stores::signer::UnwrappedGiftWithRaw {
            unwrapped: nostr::nips::nip59::UnwrappedGift {
                sender: alice.public_key(),
                rumor: del_rumor,
            },
            seal_json: String::new(),
            rumor_json: String::new(),
        };
        match classify_unwrapped_gift_wrap(dummy_wrap, raw, &bob_hex) {
            ClassifiedGiftWrap::Deletion {
                convo_key,
                deleter,
                target_ids,
                ..
            } => {
                assert_eq!(convo_key.as_deref(), Some(alice_hex.as_str()));
                assert_eq!(deleter, alice.public_key());
                assert_eq!(target_ids, vec![alice_msg2.id()]);
            }
            _ => panic!("expected ClassifiedGiftWrap::Deletion"),
        }
    }

    #[test]
    fn multi_emoji_reactions_custom_nip30_and_selective_unreact_tombstones() {
        let alice = Keys::generate();
        let bob = Keys::generate();
        let msg_id = EventId::from_byte_array([0x10; 32]);
        let r_heart = EventId::from_byte_array([0x11; 32]);
        let r_fire = EventId::from_byte_array([0x12; 32]);
        let r_custom = EventId::from_byte_array([0x13; 32]);
        let r_fire_new = EventId::from_byte_array([0x14; 32]);
        let r_bob_fire = EventId::from_byte_array([0x15; 32]);

        let mut convo = Conversation::new_for_key(
            bob.public_key().to_hex(),
            vec![bob.public_key().to_hex()],
            None,
        );

        // Alice reacts with THREE distinct emojis (including a NIP-30 custom emoji) on the same message
        assert!(convo.apply_reaction_in_place(
            msg_id,
            DmReaction {
                rumor_id: r_heart,
                sender: alice.public_key(),
                emoji: "+".to_string(),
                emoji_url: None,
                created_at: 100,
            },
            5_000,
        ));
        assert!(convo.apply_reaction_in_place(
            msg_id,
            DmReaction {
                rumor_id: r_fire,
                sender: alice.public_key(),
                emoji: "🔥".to_string(),
                emoji_url: None,
                created_at: 101,
            },
            5_000,
        ));
        assert!(convo.apply_reaction_in_place(
            msg_id,
            DmReaction {
                rumor_id: r_custom,
                sender: alice.public_key(),
                emoji: ":nostr:".to_string(),
                emoji_url: Some("https://cdn.example.com/nostr.webp".to_string()),
                created_at: 102,
            },
            5_000,
        ));
        // Bob also reacts with 🔥
        assert!(convo.apply_reaction_in_place(
            msg_id,
            DmReaction {
                rumor_id: r_bob_fire,
                sender: bob.public_key(),
                emoji: "🔥".to_string(),
                emoji_url: None,
                created_at: 103,
            },
            5_000,
        ));

        let agg = aggregate_dm_reactions(
            convo.reactions.get(&msg_id).unwrap(),
            &alice.public_key().to_hex(),
        );
        assert_eq!(agg.len(), 3, "all three distinct emojis must be preserved");
        assert_eq!(agg[0].emoji, "🔥");
        assert_eq!(agg[0].count, 2);
        assert_eq!(agg[0].my_reaction_id, Some(r_fire));
        let custom_pill = agg.iter().find(|r| r.emoji == ":nostr:").expect("custom pill");
        assert_eq!(
            custom_pill.emoji_url.as_deref(),
            Some("https://cdn.example.com/nostr.webp")
        );
        assert_eq!(custom_pill.my_reaction_id, Some(r_custom));

        // Forged unreact: Bob tries to delete Alice's 🔥 reaction -> rejected
        let _ = convo.apply_deletions_in_place(bob.public_key(), &[r_fire]);
        assert_eq!(convo.reactions.get(&msg_id).unwrap().len(), 4);

        // Authentic unreact: Alice deletes ONLY her 🔥 reaction -> ❤️, :nostr:, and Bob's 🔥 remain!
        let _ = convo.apply_deletions_in_place(alice.public_key(), &[r_fire]);
        let agg_after = aggregate_dm_reactions(
            convo.reactions.get(&msg_id).unwrap(),
            &alice.public_key().to_hex(),
        );
        assert_eq!(agg_after.len(), 3);
        let fire_pill = agg_after.iter().find(|r| r.emoji == "🔥").expect("Bob's fire remains");
        assert_eq!(fire_pill.count, 1);
        assert_eq!(fire_pill.my_reaction_id, None);

        // Replaying the deleted reaction rumor `r_fire` MUST stay tombstoned
        assert!(!convo.apply_reaction_in_place(
            msg_id,
            DmReaction {
                rumor_id: r_fire,
                sender: alice.public_key(),
                emoji: "🔥".to_string(),
                emoji_url: None,
                created_at: 101,
            },
            5_000,
        ));

        // Re-reacting later with a brand new rumor ID `r_fire_new` succeeds!
        assert!(convo.apply_reaction_in_place(
            msg_id,
            DmReaction {
                rumor_id: r_fire_new,
                sender: alice.public_key(),
                emoji: "🔥".to_string(),
                emoji_url: None,
                created_at: 120,
            },
            5_000,
        ));
        let agg_re = aggregate_dm_reactions(
            convo.reactions.get(&msg_id).unwrap(),
            &alice.public_key().to_hex(),
        );
        let fire_re = agg_re.iter().find(|r| r.emoji == "🔥").unwrap();
        assert_eq!(fire_re.count, 2);
        assert_eq!(fire_re.my_reaction_id, Some(r_fire_new));
    }

    #[test]
    fn w2_p1_16_p_tagless_self_deletion_and_no_ghost_request_rows() {
        use nostr::event::{EventBuilder, FinalizeEvent, FinalizeUnsignedEvent, Tag};
        use nostr::key::Keys;

        let _dm_lock = super::DM_STORE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        upsert_tests::with_root_scope(|| {
            clear_caches();
            let me = Keys::generate();
            let alice = Keys::generate();
            let stranger = Keys::generate();
            let me_hex = me.public_key().to_hex();
            let alice_hex = alice.public_key().to_hex();
            let stranger_hex = stranger.public_key().to_hex();
            auth_store::AUTH_STATE.write().pubkey = Some(me_hex.clone());

            // 1. Seed a real 1:1 conversation with Alice containing our message.
            let our_rumor = build_nip17_rumor(
                me.public_key(),
                &[alice.public_key()],
                "hello alice".to_string(),
                None,
                None,
            );
            let our_msg_id = our_rumor.id.unwrap();
            let wrap_stub = EventBuilder::new(Kind::GiftWrap, "w")
                .finalize(&Keys::generate())
                .unwrap();
            upsert_message_with_meta(
                ConversationMessage::Nip17 {
                    gift_wrap: wrap_stub.clone(),
                    rumor: our_rumor,
                    sender: me.public_key(),
                },
                alice_hex.clone(),
                vec![alice_hex.clone()],
                None,
            );

            // 2. A `p`-tagless self `kind:5` deletion MUST classify `convo_key = None`
            //    (NOT Note-to-Self) and delete `our_msg_id` from Alice's conversation!
            let mut p_tagless_del = EventBuilder::new(Kind::EventDeletion, "")
                .tag(Tag::event(our_msg_id))
                .finalize_unsigned(me.public_key());
            p_tagless_del.ensure_id();
            let raw_del = crate::stores::signer::UnwrappedGiftWithRaw {
                unwrapped: nostr::nips::nip59::UnwrappedGift {
                    sender: me.public_key(),
                    rumor: p_tagless_del,
                },
                seal_json: String::new(),
                rumor_json: String::new(),
            };
            match classify_unwrapped_gift_wrap(wrap_stub.clone(), raw_del, &me_hex) {
                ClassifiedGiftWrap::Deletion {
                    convo_key,
                    participants,
                    deleter,
                    target_ids,
                } => {
                    assert!(
                        convo_key.is_none(),
                        "p-tagless self kind:5 must NOT misroute to Note-to-Self"
                    );
                    assert_eq!(target_ids, vec![our_msg_id]);
                    apply_dm_deletion_tombstones(convo_key, participants, deleter, &target_ids);
                }
                _ => panic!("expected ClassifiedGiftWrap::Deletion"),
            }
            let alice_convo = CONVERSATIONS.resolve().peek_entry(&alice_hex).unwrap();
            assert!(
                alice_convo.messages.is_empty(),
                "p-tagless self deletion must remove referenced message from peer thread"
            );

            // 3. Unsolicited `kind:5` & `kind:7` wraps from a stranger MUST NOT
            //    fabricate ghost Conversation rows in `CONVERSATIONS`, while still
            //    tombstoning the target ID if it arrives later.
            let orphan_target = EventId::from_byte_array([0x42; 32]);
            apply_dm_deletion_tombstones(
                Some(stranger_hex.clone()),
                vec![stranger_hex.clone()],
                stranger.public_key(),
                &[orphan_target],
            );
            upsert_dm_reaction(
                stranger_hex.clone(),
                vec![stranger_hex.clone()],
                EventId::from_byte_array([0x43; 32]),
                DmReaction {
                    rumor_id: EventId::from_byte_array([0x44; 32]),
                    sender: stranger.public_key(),
                    emoji: "🔥".to_string(),
                    emoji_url: None,
                    created_at: 100,
                },
            );
            assert!(
                CONVERSATIONS.resolve().peek_entry(&stranger_hex).is_none(),
                "unsolicited kind:5 / kind:7 must never create ghost Message Request rows"
            );
            assert!(
                is_orphan_rumor_deleted_by(&orphan_target, &stranger.public_key()),
                "orphan deletion tombstone must still be tracked for out-of-order arrivals"
            );

            clear_caches();
            auth_store::AUTH_STATE.write().pubkey = None;
        });
    }

    #[test]
    fn phase_0_2_group_dm_mentions_only_detects_npub_handle_and_reply() {
        use nostr::event::{EventBuilder, FinalizeEvent};
        use nostr::key::Keys;
        use nostr::nips::nip19::ToBech32;

        let me = Keys::generate();
        let alice = Keys::generate();
        let bob = Keys::generate();
        let me_hex = me.public_key().to_hex();
        let me_npub = me.public_key().to_bech32().unwrap();
        let wrap_stub = EventBuilder::new(Kind::GiftWrap, "w")
            .finalize(&Keys::generate())
            .unwrap();

        let my_rumor = build_nip17_rumor(
            me.public_key(),
            &[alice.public_key(), bob.public_key()],
            "hi everyone".to_string(),
            None,
            None,
        );
        let my_msg_id = my_rumor.id.unwrap();
        let my_msg = ConversationMessage::Nip17 {
            gift_wrap: wrap_stub.clone(),
            rumor: my_rumor,
            sender: me.public_key(),
        };

        let plain_group_rumor = build_nip17_rumor(
            alice.public_key(),
            &[me.public_key(), bob.public_key()],
            "just chatting with bob".to_string(),
            None,
            None,
        );
        let plain_msg = ConversationMessage::Nip17 {
            gift_wrap: wrap_stub.clone(),
            rumor: plain_group_rumor,
            sender: alice.public_key(),
        };

        let npub_mention_rumor = build_nip17_rumor(
            alice.public_key(),
            &[me.public_key(), bob.public_key()],
            format!("hey nostr:{me_npub} check this"),
            None,
            None,
        );
        let npub_msg = ConversationMessage::Nip17 {
            gift_wrap: wrap_stub.clone(),
            rumor: npub_mention_rumor,
            sender: alice.public_key(),
        };

        let handle_mention_rumor = build_nip17_rumor(
            alice.public_key(),
            &[me.public_key(), bob.public_key()],
            "ping @patrick about tomorrow".to_string(),
            None,
            None,
        );
        let handle_msg = ConversationMessage::Nip17 {
            gift_wrap: wrap_stub.clone(),
            rumor: handle_mention_rumor,
            sender: alice.public_key(),
        };

        let reply_rumor = build_nip17_rumor(
            bob.public_key(),
            &[me.public_key(), alice.public_key()],
            "sounds good!".to_string(),
            Some(my_msg_id),
            None,
        );
        let reply_msg = ConversationMessage::Nip17 {
            gift_wrap: wrap_stub,
            rumor: reply_rumor,
            sender: bob.public_key(),
        };

        let convo_msgs = vec![my_msg, plain_msg.clone()];
        let handles = vec!["patrick".to_string()];

        assert!(
            !rumor_explicitly_mentions_us(&plain_msg, &convo_msgs, &me_hex, &handles),
            "ordinary group DM with p-tags must NOT count as explicit mention"
        );
        assert!(
            rumor_explicitly_mentions_us(&npub_msg, &convo_msgs, &me_hex, &handles),
            "nostr:npub1 mention must match"
        );
        assert!(
            rumor_explicitly_mentions_us(&handle_msg, &convo_msgs, &me_hex, &handles),
            "@handle mention must match"
        );
        assert!(
            rumor_explicitly_mentions_us(&reply_msg, &convo_msgs, &me_hex, &handles),
            "direct reply e-tag targeting our own message must match"
        );
    }

    #[test]
    fn w2_p1_14_dm_sweep_expired_messages_prunes_conversations_and_decrypted_cache() {
        use nostr::event::{EventBuilder, FinalizeEvent, FinalizeUnsignedEvent, Tag};
        use nostr::key::Keys;

        let _dm_lock = super::DM_STORE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        upsert_tests::with_root_scope(|| {
            clear_caches();
            let me = Keys::generate();
            let alice = Keys::generate();
            let me_hex = me.public_key().to_hex();
            let alice_hex = alice.public_key().to_hex();
            auth_store::AUTH_STATE.write().pubkey = Some(me_hex);

            let wrap_stub = EventBuilder::new(Kind::GiftWrap, "w")
                .finalize(&Keys::generate())
                .unwrap();

            let mut expired_rumor = EventBuilder::new(Kind::PrivateDirectMessage, "burn after reading")
                .tag(Tag::public_key(me.public_key()))
                .tag(Tag::expiration(Timestamp::from(1)))
                .finalize_unsigned(alice.public_key());
            expired_rumor.ensure_id();
            let expired_msg = ConversationMessage::Nip17 {
                gift_wrap: wrap_stub.clone(),
                rumor: expired_rumor,
                sender: alice.public_key(),
            };
            let live_rumor = build_nip17_rumor(
                alice.public_key(),
                &[me.public_key()],
                "still alive".to_string(),
                None,
                None,
            );
            let live_msg = ConversationMessage::Nip17 {
                gift_wrap: wrap_stub,
                rumor: live_rumor,
                sender: alice.public_key(),
            };

            let mut convo = Conversation::new_for_key(alice_hex.clone(), vec![alice_hex.clone()], None);
            convo.messages.push(expired_msg.clone());
            convo.messages.push(live_msg.clone());
            CONVERSATIONS.resolve().insert_entry(alice_hex.clone(), convo);
            DECRYPTED_BY_PARTNER.resolve().insert_entry(
                alice_hex.clone(),
                vec![
                    (expired_msg, DecryptedMessageBody::Plaintext("burn after reading".into())),
                    (live_msg.clone(), DecryptedMessageBody::Plaintext("still alive".into())),
                ],
            );

            let swept = sweep_expired_messages();
            assert!(swept >= 1, "sweep_expired_messages must remove expired NIP-40 rumor");
            let after_convo = CONVERSATIONS.resolve().peek_entry(&alice_hex).unwrap();
            assert_eq!(after_convo.messages.len(), 1);
            assert_eq!(after_convo.messages[0].id(), live_msg.id());
            let after_dec = DECRYPTED_BY_PARTNER.resolve().peek_entry(&alice_hex).unwrap();
            assert_eq!(after_dec.len(), 1);
            assert_eq!(after_dec[0].0.id(), live_msg.id());

            clear_caches();
            auth_store::AUTH_STATE.write().pubkey = None;
        });
    }
}
