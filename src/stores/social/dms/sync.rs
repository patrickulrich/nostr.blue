#![allow(unused_imports)]
use super::*;
use crate::error::NostrBlueError;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client::PublishResult;
use crate::stores::{auth_store, nostr_client, relay};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use dioxus_stores::Store;
use universal_time::Instant;
use lru::LruCache;
use nostr::nips::nip17;
use nostr::prelude::{Event, EventId, Filter, Kind, PublicKey, Timestamp, UnsignedEvent};
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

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

        // Route Close Friends photos/stories, private media interactions, and
        // story view receipts out of DM conversations on the shared kind-1059 stream.
        if nostrblue_protocol::close_friends::is_close_friends_post_rumor(&unwrapped.rumor) {
            crate::stores::close_friends_store::ingest_unwrapped_post(&unwrapped);
            return Ok(None);
        }
        if nostrblue_protocol::close_friends::is_private_media_reaction_rumor(&unwrapped.rumor)
            || nostrblue_protocol::close_friends::is_private_media_comment_rumor(&unwrapped.rumor)
        {
            crate::stores::close_friends_store::ingest_unwrapped_interaction(&unwrapped);
            return Ok(None);
        }
        if nostrblue_protocol::close_friends::is_story_view_receipt_rumor(&unwrapped.rumor) {
            crate::stores::stories_store::ingest_unwrapped_view_receipt(&unwrapped);
            return Ok(None);
        }

        // Route NIP-99 / Open Markets encrypted orders (kind 16) and payment
        // receipts (kind 17) out of plain DM conversations into shop_store.
        #[cfg(feature = "marketplace")]
        if nostrblue_protocol::nip99_commerce::is_commerce_rumor(&unwrapped.rumor) {
            crate::stores::shop_store::ingest_unwrapped_commerce_rumor(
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

    if !auth_store::session_current(session_gen) {
        return;
    }

    // Only advance `LAST_DM_SYNC` if an initial full history sync has already
    // completed (`> 0`). Flipping `LAST_DM_SYNC` from 0 on a live event would
    // make `has_synced()` true before `init_dms()` ever ran, truncating history.
    if LAST_DM_SYNC.resolve().data().peek().as_secs() > 0 {
        *LAST_DM_SYNC.resolve().data().write() = Timestamp::now();
    }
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

/// Serializes initial, manual, and backward-paginated DM syncs so boot
/// watchers and `/dms` route mounts never race or overwrite each other.
static INIT_DMS_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Oldest kind-1059 gift-wrap `created_at` seen so far in this session,
/// anchoring explicit on-demand backward pagination (`A6`).
pub static DM_OLDEST_WRAP_TS: GlobalSignal<Option<u64>> = Signal::global(|| None);

/// Whether older NIP-17 gift-wrap history may still exist on DM inbox relays.
pub static DM_HAS_MORE_HISTORY: GlobalSignal<bool> = Signal::global(|| false);

/// Seen DM event IDs (NIP-17 kind-1059 wraps and NIP-04 kind-4 messages) for
/// deduplicating backward pagination pages across NIP-59's 48-hour timestamp
/// randomization window.
static SEEN_DM_WRAP_IDS: std::sync::LazyLock<Mutex<std::collections::HashSet<EventId>>> =
    std::sync::LazyLock::new(|| Mutex::new(std::collections::HashSet::new()));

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

async fn init_dms_inner() -> Result<(), String> {
    let session_gen = auth_store::session_generation();
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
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
    // Resolve `NOSTR_CLIENT` AFTER `wait_for_user_relays` so login client
    // rebuilds are already swapped in before querying DM relays.
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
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
    // Capture the sync start watermark BEFORE issuing relay fetches so messages
    // arriving during slow NIP-59 unwrapping are never skipped by the next sync.
    let sync_started_at = Timestamp::now();
    let last_sync = *LAST_DM_SYNC.resolve().data().peek();
    let dm_relay_set: std::collections::HashSet<nostr::types::url::RelayUrl> = dm_relays
        .iter()
        .filter_map(|u| nostr::types::url::RelayUrl::parse(u).ok())
        .collect();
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
    let mut nip04_min_ts: Option<u64> = None;
    if let Ok(events) = received_nip04_result {
        log::info!("Fetched {} received NIP-04 DMs", events.len());
        {
            let mut seen = SEEN_DM_WRAP_IDS.lock().unwrap_or_else(|e| e.into_inner());
            for ev in &events {
                seen.insert(ev.id);
                let ts = ev.created_at.as_secs();
                nip04_min_ts = Some(nip04_min_ts.map_or(ts, |m| m.min(ts)));
            }
        }
        all_messages.extend(events);
    } else if let Err(e) = received_nip04_result {
        log::error!("Failed to fetch received NIP-04 DMs: {}", e);
    }
    if let Ok(events) = sent_nip04_result {
        log::info!("Fetched {} sent NIP-04 DMs", events.len());
        {
            let mut seen = SEEN_DM_WRAP_IDS.lock().unwrap_or_else(|e| e.into_inner());
            for ev in &events {
                seen.insert(ev.id);
                let ts = ev.created_at.as_secs();
                nip04_min_ts = Some(nip04_min_ts.map_or(ts, |m| m.min(ts)));
            }
        }
        all_messages.extend(events);
    } else if let Err(e) = sent_nip04_result {
        log::error!("Failed to fetch sent NIP-04 DMs: {}", e);
    }
    if let Some(ts) = nip04_min_ts {
        let mut oldest = OLDEST_NIP04_TS.lock().unwrap_or_else(|e| e.into_inner());
        *oldest = Some(oldest.map_or(ts, |existing| existing.min(ts)));
    }
    let nip17_ok = match nip17_all_result {
        Ok(events) => {
            log::info!(
                "Fetched {} NIP-17 DMs (gift wraps - both received and sent)",
                events.len()
            );
            let min_wrap_ts = events.iter().map(|e| e.created_at.as_secs()).min();
            {
                let mut seen = SEEN_DM_WRAP_IDS.lock().unwrap_or_else(|e| e.into_inner());
                for ev in &events {
                    seen.insert(ev.id);
                }
            }
            if let Some(ts) = min_wrap_ts {
                let merged_oldest = DM_OLDEST_WRAP_TS
                    .peek()
                    .map_or(ts, |existing| existing.min(ts));
                *DM_OLDEST_WRAP_TS.write() = Some(merged_oldest);
            }
            if last_sync.as_secs() == 0 {
                *DM_HAS_MORE_HISTORY.write() = !events.is_empty() || nip04_min_ts.is_some();
            }
            all_messages.extend(events);
            true
        }
        Err(e) => {
            log::error!("Failed to fetch NIP-17 DMs: {}", e);
            false
        }
    };
    log::info!("Loaded {} total DM events", all_messages.len());
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    let _added = ingest_dm_events_batch(all_messages, &our_hex, session_gen).await;
    if !auth_store::session_current(session_gen) {
        return Ok(());
    }
    // Only advance `LAST_DM_SYNC` when the NIP-17 inbox fetch actually
    // succeeded — advancing on a failed fetch would permanently skip history
    // behind `dm_fetch_since(sync_started_at)` on subsequent syncs.
    if nip17_ok {
        *LAST_DM_SYNC.resolve().data().write() = sync_started_at;
    } else if last_sync.as_secs() == 0 {
        return Err("Failed to fetch NIP-17 DM inbox relays".to_string());
    }
    Ok(())
}

/// Explicitly fetch an older page of NIP-17 kind-1059 gift wraps (and legacy
/// NIP-04 kind-4 messages when present) using `.until(...)` (user-initiated on
/// demand so remote signers are never flooded during cold boot). Deduplicates
/// across NIP-59's 48-hour randomized timestamp window by `EventId`, returning
/// the number of newly discovered messages added to conversations.
pub async fn load_older_dms() -> Result<usize, String> {
    let _guard = INIT_DMS_LOCK.lock().await;
    let session_gen = auth_store::session_generation();
    let pubkey_str = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let pubkey = PublicKey::parse(&pubkey_str).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let our_hex = pubkey.to_hex();

    let oldest_wrap_ts = (*DM_OLDEST_WRAP_TS.peek()).filter(|&ts| ts > 0);
    let oldest_nip04_ts = (*OLDEST_NIP04_TS.lock().unwrap_or_else(|e| e.into_inner()))
        .filter(|&ts| ts > 0);
    if oldest_wrap_ts.is_none() && oldest_nip04_ts.is_none() {
        *DM_HAS_MORE_HISTORY.write() = false;
        return Ok(0);
    }

    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let dm_relays = relay::specialty::ensure_dm_relays_connected(&client).await;
    if !auth_store::session_current(session_gen) {
        return Ok(0);
    }
    if dm_relays.is_empty() {
        return Err("No DM relays could be connected".to_string());
    }

    let mut unseen_events: Vec<Event> = Vec::new();
    let mut more_nip17 = false;
    let mut more_nip04 = false;

    if let Some(oldest_ts) = oldest_wrap_ts {
        let filter = Filter::new()
            .kind(Kind::GiftWrap)
            .pubkey(pubkey)
            .until(Timestamp::from(oldest_ts))
            .limit(DM_OLDER_PAGE_LIMIT);

        let events = relay::connection::fetch_events_from_relays(
            &client,
            filter,
            dm_relays.clone(),
            Duration::from_secs(10),
        )
        .await
        .map_err(|e| format!("Failed to fetch older DMs: {e}"))?;

        if !auth_store::session_current(session_gen) {
            return Ok(0);
        }

        let raw_count = events.len();
        let mut page_min_ts: Option<u64> = None;
        let mut new_nip17 = 0usize;
        {
            let mut seen = SEEN_DM_WRAP_IDS.lock().unwrap_or_else(|e| e.into_inner());
            for ev in events {
                let ts = ev.created_at.as_secs();
                page_min_ts = Some(page_min_ts.map_or(ts, |m| m.min(ts)));
                if seen.insert(ev.id) {
                    new_nip17 += 1;
                    unseen_events.push(ev);
                }
            }
        }
        if new_nip17 > 0 || raw_count >= DM_OLDER_PAGE_LIMIT {
            let next_oldest = match page_min_ts {
                Some(ts) if ts < oldest_ts => ts,
                _ => oldest_ts.saturating_sub(1),
            };
            *DM_OLDEST_WRAP_TS.write() = Some(next_oldest);
            more_nip17 = next_oldest > 0;
        } else {
            *DM_OLDEST_WRAP_TS.write() = Some(0);
        }
    }

    if let Some(nip04_ts) = oldest_nip04_ts {
        let recv_filter = Filter::new()
            .kind(Kind::EncryptedDirectMessage)
            .pubkey(pubkey)
            .until(Timestamp::from(nip04_ts))
            .limit(100);
        let sent_filter = Filter::new()
            .kind(Kind::EncryptedDirectMessage)
            .author(pubkey)
            .until(Timestamp::from(nip04_ts))
            .limit(100);
        let (recv_res, sent_res) = tokio::join!(
            relay::connection::fetch_events_from_relays(
                &client,
                recv_filter,
                dm_relays.clone(),
                Duration::from_secs(10),
            ),
            relay::connection::fetch_events_from_relays(
                &client,
                sent_filter,
                dm_relays,
                Duration::from_secs(10),
            )
        );
        if !auth_store::session_current(session_gen) {
            return Ok(0);
        }
        let mut nip04_events = Vec::new();
        if let Ok(evs) = recv_res {
            nip04_events.extend(evs);
        }
        if let Ok(evs) = sent_res {
            nip04_events.extend(evs);
        }
        let mut page_min_ts: Option<u64> = None;
        let mut new_nip04 = 0usize;
        {
            let mut seen = SEEN_DM_WRAP_IDS.lock().unwrap_or_else(|e| e.into_inner());
            for ev in nip04_events {
                let ts = ev.created_at.as_secs();
                page_min_ts = Some(page_min_ts.map_or(ts, |m| m.min(ts)));
                if seen.insert(ev.id) {
                    new_nip04 += 1;
                    unseen_events.push(ev);
                }
            }
        }
        let mut guard = OLDEST_NIP04_TS.lock().unwrap_or_else(|e| e.into_inner());
        if new_nip04 > 0 {
            let next_oldest = match page_min_ts {
                Some(ts) if ts < nip04_ts => ts,
                _ => nip04_ts.saturating_sub(1),
            };
            *guard = Some(next_oldest);
            more_nip04 = next_oldest > 0;
        } else {
            *guard = Some(0);
        }
    }

    *DM_HAS_MORE_HISTORY.write() = more_nip17 || more_nip04;

    if unseen_events.is_empty() {
        return Ok(0);
    }

    let added = ingest_dm_events_batch(unseen_events, &our_hex, session_gen).await;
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
    let mut batch_reactions: Vec<(String, Vec<String>, EventId, PublicKey, String, u64)> =
        Vec::new();

    for msg in all_messages {
        if !auth_store::session_current(session_gen) {
            return 0;
        }
        if msg.kind == Kind::GiftWrap {
            let Some(ref signer) = gift_signer else {
                log::error!("Failed to unwrap gift wrap: no signer available");
                continue;
            };
            match unwrap_gift_wrap_cached(&**signer, &msg).await {
                Ok(unwrapped) => {
                    if !auth_store::session_current(session_gen) {
                        return 0;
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
                    if nostrblue_protocol::close_friends::is_close_friends_post_rumor(
                        &unwrapped.rumor,
                    ) {
                        crate::stores::close_friends_store::ingest_unwrapped_post(&unwrapped);
                        continue;
                    }
                    if nostrblue_protocol::close_friends::is_private_media_reaction_rumor(
                        &unwrapped.rumor,
                    ) || nostrblue_protocol::close_friends::is_private_media_comment_rumor(
                        &unwrapped.rumor,
                    ) {
                        crate::stores::close_friends_store::ingest_unwrapped_interaction(
                            &unwrapped,
                        );
                        continue;
                    }
                    if nostrblue_protocol::close_friends::is_story_view_receipt_rumor(
                        &unwrapped.rumor,
                    ) {
                        crate::stores::stories_store::ingest_unwrapped_view_receipt(&unwrapped);
                        continue;
                    }
                    let Some((convo_key, participants, subject)) =
                        classify_nip17_conversation(&unwrapped.rumor, unwrapped.sender, our_hex)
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
                            batch_reactions.push((
                                convo_key,
                                participants,
                                target_id,
                                unwrapped.sender,
                                emoji,
                                unwrapped.rumor.created_at.as_secs(),
                            ));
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

                    let conversation_msg = ConversationMessage::Nip17 {
                        gift_wrap: msg,
                        rumor: unwrapped.rumor,
                        sender: unwrapped.sender,
                    };
                    batch_messages.push((convo_key, participants, subject, conversation_msg));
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
            let raw_other = if msg.pubkey.to_hex().eq_ignore_ascii_case(our_hex) {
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
    let last_read_map = DM_LAST_READ.peek().clone();
    let active_key = ACTIVE_DM_CONVERSATION.peek().clone();
    let mut newly_added = 0usize;
    let total_conversations = {
        let mut conversations = CONVERSATIONS.resolve().data();
        let mut store = conversations.write();
        for (convo_key, participants, target_id, sender, emoji, react_ts) in batch_reactions {
            let convo = store.entry(convo_key.clone()).or_insert_with(|| {
                Conversation::new_for_key(convo_key, participants, None)
            });
            let ts_key = (target_id, sender);
            if convo
                .reaction_timestamps
                .get(&ts_key)
                .is_some_and(|&prev| react_ts < prev)
            {
                continue;
            }
            convo.reaction_timestamps.insert(ts_key, react_ts);
            let list = convo.reactions.entry(target_id).or_default();
            if let Some(existing) = list.iter_mut().find(|(pk, _)| *pk == sender) {
                existing.1 = emoji;
            } else {
                list.push((sender, emoji));
            }
        }
        for (convo_key, participants, subject, msg) in batch_messages {
            let msg_ts = msg.created_at().as_secs();
            let convo = store.entry(convo_key.clone()).or_insert_with(|| {
                Conversation::new_for_key(convo_key, participants, subject.clone())
            });
            if subject.is_some() && msg_ts >= convo.subject_updated_at {
                convo.subject = subject;
                convo.subject_updated_at = msg_ts;
            }
            if !convo.messages.iter().any(|existing| existing.id() == msg.id()) {
                convo.messages.push(msg);
                newly_added += 1;
            }
        }
        for conversation in store.values_mut() {
            conversation.messages.retain(|m| !m.is_expired());
            conversation.messages.sort_by_key(|a| a.created_at());
            if active_key.as_deref() == Some(conversation.pubkey.as_str()) {
                conversation.unread_count = 0;
            } else {
                let last_read = last_read_map.get(&conversation.pubkey).copied().unwrap_or(0);
                conversation.unread_count =
                    compute_unread_for_messages(&conversation.messages, our_hex, last_read);
            }
        }
        store.len()
    };
    log::info!(
        "Organized into {} conversations ({} new message(s))",
        total_conversations,
        newly_added
    );
    newly_added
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
