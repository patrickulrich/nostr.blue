#![allow(unused_imports)]
use super::*;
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
