//! Channel Store — NIP-28 Public Chat Channels + NIP-51 `kind:10005` Public Chats List
//!
//! NIP-28 Event Kinds:
//! - 40: Channel creation (`Kind::ChannelCreation`)
//! - 41: Channel metadata update (`Kind::ChannelMetadata`)
//! - 42: Channel message (`Kind::ChannelMessage`)
//! - 43: Hide message (`Kind::ChannelHideMessage` — client-side moderation)
//! - 44: Mute user (`Kind::ChannelMuteUser` — client-side moderation)
//!
//! NIP-51 Event Kind:
//! - 10005: Public Chats (`Kind::PublicChats` — user's joined channels list)

use nostrblue_protocol::CompactSortExt;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client::{
    fetch_events_db_merge, fetch_with_client, get_client, FetchProfile, FetchTarget, HAS_SIGNER,
};
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::replaceable_publish::{
    publish_verified_replaceable, wait_for_delivery, ListMutation,
};
use crate::utils::custom_emoji::build_custom_emoji_tags;
use dioxus::prelude::*;
use nostr::event::Event;
use nostr::nips::nip19::Nip19;
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const CHANNEL_CACHE_CAP: usize = 300;
const METADATA_CACHE_CAP: usize = 300;
/// Cap on untrusted per-channel relay hints / kind-40/41 declared relays so a
/// single channel event cannot fan out across unbounded relays.
pub const MAX_CHANNEL_RELAYS: usize = 8;

/// Parsed NIP-28 channel (`kind:40`).
#[derive(Clone, Debug, PartialEq)]
pub struct Channel {
    pub id: String,
    pub pubkey: String,
    pub name: Option<String>,
    pub about: Option<String>,
    pub picture: Option<String>,
    pub relays: Vec<String>,
    pub categories: Vec<String>,
    pub created_at: u64,
    pub event: Event,
}

/// Parsed channel metadata update (`kind:41`).
#[derive(Clone, Debug, PartialEq)]
pub struct ChannelMetadataUpdate {
    pub channel_id: String,
    pub name: Option<String>,
    pub about: Option<String>,
    pub picture: Option<String>,
    pub relays: Vec<String>,
    pub categories: Vec<String>,
    pub updated_at: u64,
}

/// Reactive O(1) channel store keyed by hex event ID.
pub static CHANNELS_STORE: GlobalEntityStore<String, Channel> =
    Global::new(|| EntityMap::new(CHANNEL_CACHE_CAP));

/// Reactive O(1) latest `kind:41` metadata overlay keyed by hex channel ID.
pub static CHANNEL_METADATA_STORE: GlobalEntityStore<String, ChannelMetadataUpdate> =
    Global::new(|| EntityMap::new(METADATA_CACHE_CAP));

/// Account-scoped joined public chat channel IDs (NIP-51 `kind:10005`).
pub static USER_PUBLIC_CHATS: GlobalSignal<Vec<String>> = GlobalSignal::new(Vec::new);

/// Whether the signed-in user's `kind:10005` list has been fetched.
pub static USER_PUBLIC_CHATS_LOADED: GlobalSignal<bool> = GlobalSignal::new(|| false);

/// Account-scoped hidden NIP-28 message IDs (`kind:43`).
pub static HIDDEN_CHANNEL_MESSAGES: GlobalSignal<HashSet<String>> = GlobalSignal::new(HashSet::new);

/// Account-scoped muted NIP-28 user pubkeys (`kind:44`).
pub static MUTED_CHANNEL_USERS: GlobalSignal<HashSet<String>> = GlobalSignal::new(HashSet::new);

/// Serialize `kind:10005` replaceable list mutations so concurrent join/leave
/// taps never drop each other in the publish queue.
static PUBLIC_CHATS_PUBLISH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Reset account-scoped channel state on logout (called from `account_reset.rs`).
pub fn reset_account_state() {
    USER_PUBLIC_CHATS.write().clear();
    *USER_PUBLIC_CHATS_LOADED.write() = false;
    HIDDEN_CHANNEL_MESSAGES.write().clear();
    MUTED_CHANNEL_USERS.write().clear();
}

#[cfg(any(test, feature = "test-support"))]
pub mod account_reset_test_hooks {
    use super::*;

    pub fn seed() {
        *USER_PUBLIC_CHATS.write() = vec!["ch_test_1".to_string()];
        *USER_PUBLIC_CHATS_LOADED.write() = true;
        HIDDEN_CHANNEL_MESSAGES
            .write()
            .insert("msg_hidden_1".to_string());
        MUTED_CHANNEL_USERS.write().insert("pk_muted_1".to_string());
    }

    pub fn is_cleared() -> bool {
        USER_PUBLIC_CHATS.peek().is_empty()
            && !*USER_PUBLIC_CHATS_LOADED.peek()
            && HIDDEN_CHANNEL_MESSAGES.peek().is_empty()
            && MUTED_CHANNEL_USERS.peek().is_empty()
    }
}

// ─── Parsing ────────────────────────────────────────────────────────────────

/// Parse a `kind:40` channel creation event.
pub fn parse_channel_creation(event: &Event) -> Option<Channel> {
    if event.kind != Kind::ChannelCreation {
        return None;
    }

    let (name, about, picture, relays) = parse_channel_content(&event.content);
    let categories = extract_categories(event);

    Some(Channel {
        id: event.id.to_hex(),
        pubkey: event.pubkey.to_hex(),
        name,
        about,
        picture,
        relays,
        categories,
        created_at: event.created_at.as_secs(),
        event: event.clone(),
    })
}

/// Parse a `kind:41` channel metadata event, validating creator pubkey.
pub fn parse_channel_metadata(
    event: &Event,
    creator_pubkey: &str,
) -> Option<ChannelMetadataUpdate> {
    if event.kind != Kind::ChannelMetadata {
        return None;
    }

    if !event.pubkey.to_hex().eq_ignore_ascii_case(creator_pubkey) {
        return None;
    }

    let channel_id = event
        .tags
        .iter()
        .find(|t| t.kind() == "e")
        .and_then(|t| t.content())
        .and_then(|raw| EventId::from_hex(raw.trim()).ok())
        .map(|eid| eid.to_hex())?;

    let (name, about, picture, relays) = parse_channel_content(&event.content);
    let categories = extract_categories(event);

    Some(ChannelMetadataUpdate {
        channel_id,
        name,
        about,
        picture,
        relays,
        categories,
        updated_at: event.created_at.as_secs(),
    })
}

fn extract_categories(event: &Event) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for tag in event.tags.iter() {
        let s = tag.as_slice();
        if s.first().map(String::as_str) == Some("t")
            && let Some(raw) = s.get(1)
        {
            let norm = raw.trim().trim_start_matches('#').to_ascii_lowercase();
            if !norm.is_empty() && norm.len() <= 32 && seen.insert(norm.clone()) {
                out.push(norm);
            }
        }
    }
    out
}

/// Parse JSON content for `name` / `about` / `picture` / `relays`.
fn parse_channel_content(
    content: &str,
) -> (Option<String>, Option<String>, Option<String>, Vec<String>) {
    let parsed: serde_json::Value = serde_json::from_str(content).unwrap_or_default();
    let name = parsed
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let about = parsed
        .get("about")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let picture = parsed
        .get("picture")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && crate::utils::is_valid_http_url(s))
        .map(str::to_string);
    let relays = parsed
        .get("relays")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .filter(|s| s.starts_with("wss://") || s.starts_with("ws://"))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    (name, about, picture, relays)
}

/// Extract the direct reply target event ID (if any) from a NIP-28 `kind:42`
/// message's NIP-10 `e` tags, ignoring the channel's own `root` tag and `mention`
/// tags, and validating 64-hex event IDs.
pub fn extract_reply_target(event: &Event, channel_id_hex: &str) -> Option<String> {
    // Prefer an explicit `reply` marker
    for tag in event.tags.iter() {
        let s = tag.as_slice();
        if s.first().map(String::as_str) == Some("e")
            && s.get(3).is_some_and(|m| m.eq_ignore_ascii_case("reply"))
            && let Some(raw_id) = s.get(1)
            && let Ok(eid) = EventId::from_hex(raw_id.trim())
        {
            let hex = eid.to_hex();
            if !hex.eq_ignore_ascii_case(channel_id_hex) {
                return Some(hex);
            }
        }
    }
    // Fallback: any unmarked `e` tag that is neither the channel `root` nor a `mention`
    for tag in event.tags.iter() {
        let s = tag.as_slice();
        if s.first().map(String::as_str) == Some("e")
            && !s
                .get(3)
                .is_some_and(|m| m.eq_ignore_ascii_case("root") || m.eq_ignore_ascii_case("mention"))
            && let Some(raw_id) = s.get(1)
            && let Ok(eid) = EventId::from_hex(raw_id.trim())
        {
            let hex = eid.to_hex();
            if !hex.eq_ignore_ascii_case(channel_id_hex) {
                return Some(hex);
            }
        }
    }
    None
}

// ─── Reactive Cache Helpers ─────────────────────────────────────────────────

pub fn get_cached_channel(event_id: &str) -> Option<Channel> {
    CHANNELS_STORE.resolve().peek_entry(event_id)
}

pub fn cache_channel(channel: Channel) {
    CHANNELS_STORE
        .resolve()
        .insert_entry(channel.id.clone(), channel);
}

pub fn cache_channel_metadata(meta: ChannelMetadataUpdate) {
    let store = CHANNEL_METADATA_STORE.resolve();
    if let Some(existing) = store.peek_entry(&meta.channel_id)
        && existing.updated_at > meta.updated_at
    {
        return;
    }
    store.insert_entry(meta.channel_id.clone(), meta);
}

/// Untracked effective channel display info `(name, about, picture)`.
pub fn get_channel_display_info(
    channel: &Channel,
) -> (Option<String>, Option<String>, Option<String>) {
    if let Some(meta) = CHANNEL_METADATA_STORE.resolve().peek_entry(&channel.id) {
        (
            meta.name.or_else(|| channel.name.clone()),
            meta.about.or_else(|| channel.about.clone()),
            meta.picture.or_else(|| channel.picture.clone()),
        )
    } else {
        (
            channel.name.clone(),
            channel.about.clone(),
            channel.picture.clone(),
        )
    }
}

/// Effective display metadata for a channel (kind 40 merged with newest creator-signed kind 41).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChannelEffectiveInfo {
    pub name: Option<String>,
    pub about: Option<String>,
    pub picture: Option<String>,
    pub relays: Vec<String>,
    pub categories: Vec<String>,
}

/// Reactive effective channel display info.
/// Subscribes only to this channel's `kind:41` key in `CHANNEL_METADATA_STORE`.
pub fn get_channel_effective_info_tracked(channel: &Channel) -> ChannelEffectiveInfo {
    if let Some(meta) = CHANNEL_METADATA_STORE.resolve().get_tracked(&channel.id) {
        let relays = if !meta.relays.is_empty() {
            meta.relays
        } else {
            channel.relays.clone()
        };
        let categories = if !meta.categories.is_empty() {
            meta.categories
        } else {
            channel.categories.clone()
        };
        ChannelEffectiveInfo {
            name: meta.name.or_else(|| channel.name.clone()),
            about: meta.about.or_else(|| channel.about.clone()),
            picture: meta.picture.or_else(|| channel.picture.clone()),
            relays,
            categories,
        }
    } else {
        ChannelEffectiveInfo {
            name: channel.name.clone(),
            about: channel.about.clone(),
            picture: channel.picture.clone(),
            relays: channel.relays.clone(),
            categories: channel.categories.clone(),
        }
    }
}

/// Check (tracked) whether the current user has joined a channel in `kind:10005`.
pub fn is_public_chat_joined_tracked(channel_id: &str) -> bool {
    USER_PUBLIC_CHATS
        .read()
        .iter()
        .any(|id| id.eq_ignore_ascii_case(channel_id))
}

// ─── Filters ────────────────────────────────────────────────────────────────

pub fn channel_messages_filter_until(
    channel_id: EventId,
    limit: usize,
    until: Option<u64>,
) -> Filter {
    let mut filter = Filter::new()
        .kind(Kind::ChannelMessage)
        .event(channel_id)
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    filter
}

pub fn channel_metadata_filter(channel_id: EventId) -> Filter {
    Filter::new()
        .kind(Kind::ChannelMetadata)
        .event(channel_id)
        .limit(5)
}

pub fn channel_messages_realtime_filter_since(channel_id: EventId, since: Timestamp) -> Filter {
    let overlap_since = Timestamp::from_secs(since.as_secs().saturating_sub(60));
    Filter::new()
        .kind(Kind::ChannelMessage)
        .event(channel_id)
        .since(overlap_since)
}

/// Parse a NIP-25 `kind:7` reaction targeting a NIP-28 `kind:42` message.
///
/// Per NIP-25, the **last** `e` tag identifies the reacted-to message.
/// Normalizes `""` and `"+"` to `"❤️"`, skips `"-"` dislikes, and returns
/// `(target_msg_id_hex_lower, emoji, author_hex_lower)`.
pub fn parse_channel_reaction(event: &Event) -> Option<(String, String, String)> {
    if event.kind != Kind::Reaction {
        return None;
    }
    let target_id = event
        .tags
        .iter()
        .rev()
        .find_map(|tag| {
            let s = tag.as_slice();
            if s.first().map(String::as_str) == Some("e") {
                let raw = s.get(1)?.trim();
                EventId::from_hex(raw).ok().map(|eid| eid.to_hex())
            } else {
                None
            }
        })?;
    let trimmed = event.content.trim();
    if trimmed == "-" {
        return None;
    }
    let emoji = if trimmed.is_empty() || trimmed == "+" {
        "❤️".to_string()
    } else {
        trimmed.chars().take(64).collect()
    };
    Some((target_id, emoji, event.pubkey.to_hex().to_ascii_lowercase()))
}

// ─── Channel Target Relay Routing ───────────────────────────────────────────

/// Combine `nevent` relay hints, declared kind-40/41 channel relays, and the
/// user's baseline READ/WRITE relays into a deduplicated, normalized relay list
/// (`wss://` or localhost `ws://` only).
///
/// Channel-specific relays (`nevent_hints` followed by `declared_relays`) are
/// capped at [`MAX_CHANNEL_RELAYS`] before merging `user_relays` so untrusted
/// channel metadata cannot widen fan-out unboundedly while never dropping the
/// user's own baseline relays.
pub fn compute_channel_target_relays(
    nevent_hints: &[String],
    declared_relays: &[String],
    user_relays: &[String],
) -> Vec<String> {
    let clean_hints: Vec<String> = nevent_hints.iter().map(|s| s.trim().to_string()).collect();
    let clean_declared: Vec<String> = declared_relays
        .iter()
        .map(|s| s.trim().to_string())
        .collect();
    let clean_user: Vec<String> = user_relays.iter().map(|s| s.trim().to_string()).collect();

    let mut channel_specific = crate::stores::relay::room_relays::effective_room_relays(
        &[],
        &clean_hints,
        &clean_declared,
    );
    channel_specific.truncate(MAX_CHANNEL_RELAYS);
    crate::stores::relay::room_relays::effective_room_relays(
        &channel_specific,
        &[],
        &clean_user,
    )
}

/// Build `FetchTarget::Targeted` entries for a channel's extra relays (capped
/// at [`MAX_CHANNEL_RELAYS`], deduplicated, valid `wss://` or localhost `ws://`).
pub fn build_channel_fetch_targets(
    channel_relays: &[String],
    filter: &Filter,
) -> Vec<(RelayUrl, Vec<Filter>)> {
    compute_channel_target_relays(channel_relays, &[], &[])
        .into_iter()
        .filter_map(|u| RelayUrl::parse(&u).ok())
        .map(|url| (url, vec![filter.clone()]))
        .collect()
}

/// Compute the extra channel relays passed to `enqueue_builder_to_relays_and_outbox`,
/// which merges them with the user's NIP-65 WRITE outbox relays.
pub fn channel_publish_extra_relays(
    primary_relay: Option<&RelayUrl>,
    channel_relays: &[String],
) -> Vec<String> {
    let primary: Vec<String> = primary_relay
        .map(|u| vec![u.to_string()])
        .unwrap_or_default();
    compute_channel_target_relays(&primary, channel_relays, &[])
}

/// Read the user's baseline READ relays safely (returns empty outside a Dioxus
/// runtime so unit tests / detached background tasks never panic).
pub fn current_user_read_relays() -> Vec<String> {
    if dioxus::core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    crate::stores::relay::nip65::get_read_relays()
}

/// Fetch `filter` from BOTH the local DB + user READ pool (`fetch_events_db_merge`)
/// AND any channel-specific relays (`FetchTarget::Targeted`) currently in the
/// pool (including `GOSSIP`-only room relays added via `ensure_room_relays`),
/// deduplicating merged events by `EventId`.
pub async fn fetch_channel_events_with_relays(
    filter: Filter,
    channel_relays: &[String],
    profile: FetchProfile,
) -> std::result::Result<Vec<Event>, String> {
    let targets = build_channel_fetch_targets(channel_relays, &filter);
    if targets.is_empty() {
        return fetch_events_db_merge(filter, profile.timeout()).await;
    }

    let pool_fut = fetch_events_db_merge(filter.clone(), profile.timeout());
    let targeted_fut = async {
        let Some(client) = get_client() else {
            return Err("Client not initialized".to_string());
        };
        let members: HashSet<RelayUrl> = client.relays().all().await.into_keys().collect();
        let member_targets: Vec<(RelayUrl, Vec<Filter>)> = targets
            .into_iter()
            .filter(|(url, _)| members.contains(url))
            .collect();
        if member_targets.is_empty() {
            return Ok(Vec::new());
        }
        fetch_with_client(&client, FetchTarget::Targeted(member_targets), profile)
            .await
            .map_err(|e| e.to_string())
    };

    let (pool_res, targeted_res) = futures::join!(pool_fut, targeted_fut);
    let mut seen = HashSet::new();
    let mut merged = Vec::new();
    let mut any_ok = false;
    let mut first_err: Option<String> = None;

    for res in [pool_res, targeted_res] {
        match res {
            Ok(events) => {
                any_ok = true;
                for ev in events {
                    if seen.insert(ev.id) {
                        merged.push(ev);
                    }
                }
            }
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }

    if any_ok {
        Ok(merged)
    } else {
        Err(first_err.unwrap_or_else(|| "Channel relay fetch failed".to_string()))
    }
}

/// Chunked historical `kind:7` fetch for a slice of channel message IDs (`<= 100` per filter),
/// querying both DB/user READ relays and any channel-specific target relays.
pub async fn fetch_channel_reactions(
    message_ids: &[EventId],
    channel_relays: &[String],
) -> std::result::Result<Vec<Event>, String> {
    if message_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut unique_ids = Vec::with_capacity(message_ids.len());
    let mut seen_req = HashSet::new();
    for id in message_ids {
        if seen_req.insert(*id) {
            unique_ids.push(*id);
        }
    }
    let mut combined = Vec::new();
    let mut seen_ev = HashSet::new();
    for chunk in unique_ids.chunks(100) {
        let filter = Filter::new()
            .kind(Kind::Reaction)
            .events(chunk.to_vec())
            .limit(chunk.len().saturating_mul(10).clamp(100, 1000));
        if let Ok(events) =
            fetch_channel_events_with_relays(filter, channel_relays, FetchProfile::Ui).await
        {
            for ev in events {
                if seen_ev.insert(ev.id) {
                    combined.push(ev);
                }
            }
        }
    }
    Ok(combined)
}

/// Build a live NIP-25 `kind:7` subscription filter for the given channel message IDs.
pub fn channel_reactions_realtime_filter(
    message_ids: Vec<EventId>,
    since: Timestamp,
) -> Option<Filter> {
    if message_ids.is_empty() {
        return None;
    }
    let overlap_since = Timestamp::from_secs(since.as_secs().saturating_sub(60));
    Some(
        Filter::new()
            .kind(Kind::Reaction)
            .events(message_ids)
            .since(overlap_since),
    )
}

pub fn channel_creation_by_id_filter(event_id: EventId) -> Filter {
    Filter::new()
        .kind(Kind::ChannelCreation)
        .id(event_id)
        .limit(1)
}

pub fn channels_discovery_filter_until(limit: usize, until: Option<u64>) -> Filter {
    let mut filter = Filter::new().kind(Kind::ChannelCreation).limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    filter
}

// ─── Fetching ───────────────────────────────────────────────────────────────

pub async fn fetch_channels_page(
    limit: usize,
    until: Option<u64>,
) -> std::result::Result<Vec<Channel>, String> {
    let filter = channels_discovery_filter_until(limit, until);
    let events = fetch_events_db_merge(filter, Duration::from_secs(15)).await?;
    let mut channels: Vec<Channel> = events.iter().filter_map(parse_channel_creation).collect();
    channels.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    for ch in &channels {
        cache_channel(ch.clone());
    }
    Ok(channels)
}

/// Fetch specific `kind:40` channel creation events by hex IDs (e.g. for My Chats `kind:10005`).
pub async fn fetch_channels_by_ids(ids: &[String]) -> std::result::Result<Vec<Channel>, String> {
    let mut results: Vec<Channel> = Vec::new();
    let mut missing: Vec<EventId> = Vec::new();
    for id in ids {
        if let Some(cached) = get_cached_channel(id) {
            results.push(cached);
        } else if let Ok(eid) = EventId::from_hex(id) {
            missing.push(eid);
        }
    }
    if !missing.is_empty() {
        let filter = Filter::new()
            .kind(Kind::ChannelCreation)
            .ids(missing.clone())
            .limit(missing.len());
        let events = fetch_events_db_merge(filter, Duration::from_secs(12)).await?;
        for ev in &events {
            if let Some(ch) = parse_channel_creation(ev) {
                cache_channel(ch.clone());
                results.push(ch);
            }
        }
    }
    results.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(results)
}

/// Batch-fetch `kind:41` metadata updates for a slice of channels and merge the
/// newest creator-verified update per channel into `CHANNEL_METADATA_STORE`.
pub async fn batch_fetch_channel_metadata(channels: &[Channel]) {
    if channels.is_empty() {
        return;
    }
    let mut creator_by_id: HashMap<String, String> = HashMap::new();
    let mut eids: Vec<EventId> = Vec::new();
    for ch in channels {
        if let Ok(eid) = EventId::from_hex(&ch.id) {
            creator_by_id.insert(ch.id.to_ascii_lowercase(), ch.pubkey.clone());
            eids.push(eid);
        }
    }
    if eids.is_empty() {
        return;
    }
    let filter = Filter::new()
        .kind(Kind::ChannelMetadata)
        .events(eids)
        .limit(channels.len().saturating_mul(2).max(20));
    let Ok(events) = fetch_events_db_merge(filter, Duration::from_secs(8)).await else {
        return;
    };
    let mut newest: HashMap<String, ChannelMetadataUpdate> = HashMap::new();
    for ev in &events {
        let target_id = ev
            .tags
            .iter()
            .find(|t| t.kind() == "e")
            .and_then(|t| t.content())
            .map(str::to_ascii_lowercase);
        let Some(tid) = target_id else { continue };
        let Some(creator) = creator_by_id.get(&tid) else {
            continue;
        };
        if let Some(meta) = parse_channel_metadata(ev, creator) {
            let replace = newest
                .get(&meta.channel_id)
                .is_none_or(|prev| meta.updated_at >= prev.updated_at);
            if replace {
                newest.insert(meta.channel_id.clone(), meta);
            }
        }
    }
    for (_, meta) in newest {
        cache_channel_metadata(meta);
    }
}

/// Fetch a chronological page of `kind:42` messages for a channel (supports scroll-up `until`),
/// querying both DB/user READ relays and any channel-specific target relays.
pub async fn fetch_channel_messages_page(
    channel_id: EventId,
    limit: usize,
    until: Option<u64>,
    channel_relays: &[String],
) -> std::result::Result<Vec<Event>, String> {
    let filter = channel_messages_filter_until(channel_id, limit, until);
    let events =
        fetch_channel_events_with_relays(filter, channel_relays, FetchProfile::Std).await?;
    let mut sorted: Vec<Event> = events.into_iter().collect();
    sorted.sort_compact_by_key(|e| (e.created_at, e.id));
    Ok(sorted)
}

/// Search channels: instant local cache match merged with NIP-50 `FetchProfile::Search`.
/// Never downloads 500 unindexed events from general relays on every keystroke.
pub async fn search_channels(
    query: &str,
    limit: usize,
) -> std::result::Result<Vec<Channel>, String> {
    let query_trimmed = query.trim();
    if query_trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let query_lower = query_trimmed.to_ascii_lowercase();

    // 1. Instant local cache hits (name, about, categories)
    let mut by_id: HashMap<String, Channel> = HashMap::new();
    for (_, ch) in CHANNELS_STORE.resolve().snapshot_entries() {
        let (name, about, _) = get_channel_display_info(&ch);
        let name_hit = name
            .as_deref()
            .is_some_and(|n| n.to_ascii_lowercase().contains(&query_lower));
        let about_hit = about
            .as_deref()
            .is_some_and(|a| a.to_ascii_lowercase().contains(&query_lower));
        let cat_hit = ch
            .categories
            .iter()
            .any(|t| t.to_ascii_lowercase().contains(&query_lower));
        if name_hit || about_hit || cat_hit {
            by_id.insert(ch.id.clone(), ch);
        }
    }

    // 2. NIP-50 relay search (fast, bounded)
    if let Some(client) = get_client() {
        let search_filter = Filter::new()
            .kind(Kind::ChannelCreation)
            .search(query_trimmed)
            .limit(limit);
        if let Ok(events) = crate::stores::nostr_client::fetch_with_client(
            &client,
            crate::stores::nostr_client::FetchTarget::Auto(vec![search_filter]),
            crate::stores::nostr_client::FetchProfile::Search,
        )
        .await
        {
            for ev in &events {
                if let Some(ch) = parse_channel_creation(ev) {
                    cache_channel(ch.clone());
                    by_id.entry(ch.id.clone()).or_insert(ch);
                }
            }
        }
    }

    let mut channels: Vec<Channel> = by_id.into_values().collect();
    channels.sort_compact_by(|a, b| {
        let (an, _, _) = get_channel_display_info(a);
        let (bn, _, _) = get_channel_display_info(b);
        let a_name = an
            .as_deref()
            .is_some_and(|n| n.to_ascii_lowercase().contains(&query_lower));
        let b_name = bn
            .as_deref()
            .is_some_and(|n| n.to_ascii_lowercase().contains(&query_lower));
        b_name
            .cmp(&a_name)
            .then_with(|| b.created_at.cmp(&a.created_at))
    });
    channels.truncate(limit);
    Ok(channels)
}

// ─── NIP-51 kind:10005 Public Chats List ────────────────────────────────────

fn commit_user_public_chats_if_current(
    session_gen: u64,
    ids: &[String],
) -> std::result::Result<(), String> {
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    if dioxus::core::Runtime::try_current().is_some() {
        *USER_PUBLIC_CHATS.write() = ids.to_vec();
        *USER_PUBLIC_CHATS_LOADED.write() = true;
    }
    Ok(())
}

/// Fetch the signed-in user's `kind:10005` (`Kind::PublicChats`) channel list,
/// merging both public `e` tags and NIP-44 encrypted private items in `.content`.
pub async fn fetch_user_public_chats() -> std::result::Result<Vec<String>, String> {
    let session_gen = crate::stores::auth_store::session_generation();
    if dioxus::core::Runtime::try_current().is_none() || !*HAS_SIGNER.peek() {
        return Ok(Vec::new());
    }
    let pk_hex = crate::stores::auth_store::get_pubkey().ok_or("Not signed in")?;
    let pk = PublicKey::parse(&pk_hex).map_err(|e| e.to_string())?;

    let filter = Filter::new()
        .kind(Kind::PublicChats)
        .author(pk)
        .limit(1);
    let events = fetch_events_db_merge(filter, Duration::from_secs(10)).await?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Account session changed".to_string());
    }
    let mut ids: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    if let Some(ev) = events.into_iter().max_by_key(|e| e.created_at) {
        // Public `e` tags
        for tag in ev.tags.iter() {
            let s = tag.as_slice();
            if s.first().map(String::as_str) == Some("e")
                && let Some(raw_id) = s.get(1)
                && EventId::from_hex(raw_id).is_ok()
            {
                let norm = raw_id.to_ascii_lowercase();
                if seen.insert(norm.clone()) {
                    ids.push(norm);
                }
            }
        }
        // Optional NIP-44 encrypted private items in content (`[["e", "<id>", ...], ...]`)
        if !ev.content.trim().is_empty() {
            let decrypted = crate::utils::self_encrypt::decrypt_from_self_signer::<Vec<Vec<String>>>(
                &ev.content,
            )
            .await;
            if !crate::stores::auth_store::session_current(session_gen) {
                return Err("Account session changed".to_string());
            }
            if let Ok(private_tags) = decrypted {
                for tag_vec in private_tags {
                    if tag_vec.first().map(String::as_str) == Some("e")
                        && let Some(raw_id) = tag_vec.get(1)
                        && EventId::from_hex(raw_id).is_ok()
                    {
                        let norm = raw_id.to_ascii_lowercase();
                        if seen.insert(norm.clone()) {
                            ids.push(norm);
                        }
                    }
                }
            }
        }
    }

    commit_user_public_chats_if_current(session_gen, &ids)?;
    Ok(ids)
}

fn channel_e_tag(channel_id: &str, relay_hint: Option<&str>) -> std::result::Result<Tag, String> {
    let mut parts = vec!["e".to_string(), channel_id.to_ascii_lowercase()];
    if let Some(relay) = relay_hint.filter(|r| !r.trim().is_empty()) {
        parts.push(relay.trim().to_string());
    }
    Tag::parse(parts).map_err(|e| format!("Invalid channel tag: {e}"))
}

/// Join / bookmark a NIP-28 public channel in the user's NIP-51 `kind:10005` list.
pub async fn join_public_chat(
    channel_id: &str,
    relay_hint: Option<&str>,
) -> std::result::Result<(), String> {
    let norm = EventId::from_hex(channel_id)
        .map_err(|e| format!("Invalid channel ID: {e}"))?
        .to_hex();
    let session_gen = crate::stores::auth_store::session_generation();
    let tag = channel_e_tag(&norm, relay_hint)?;
    {
        let _guard = PUBLIC_CHATS_PUBLISH_LOCK.lock().await;
        if !crate::stores::auth_store::session_current(session_gen) {
            return Err("Account session changed".to_string());
        }
        let published = publish_verified_replaceable(
            Kind::PublicChats,
            None,
            ListMutation::add(tag),
            QueueEventType::Channel,
        )
        .await
        .map_err(|e| e.to_string())?;
        wait_for_delivery(published.event_id, "public chats list").await?;
    }
    if !crate::stores::auth_store::session_current(session_gen) {
        return Ok(());
    }
    let mut list = USER_PUBLIC_CHATS.write();
    if !list.iter().any(|id| id.eq_ignore_ascii_case(&norm)) {
        list.insert(0, norm);
    }
    Ok(())
}

/// Remove a NIP-28 public channel from the user's NIP-51 `kind:10005` list.
pub async fn leave_public_chat(channel_id: &str) -> std::result::Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let norm = EventId::from_hex(channel_id)
        .map_err(|e| format!("Invalid channel ID: {e}"))?
        .to_hex();
    let target = norm.clone();
    {
        let _guard = PUBLIC_CHATS_PUBLISH_LOCK.lock().await;
        if !crate::stores::auth_store::session_current(session_gen) {
            return Err("Account session changed".to_string());
        }
        let published = publish_verified_replaceable(
            Kind::PublicChats,
            None,
            ListMutation::remove_where(move |t| {
                let s = t.as_slice();
                s.first().map(String::as_str) == Some("e")
                    && s.get(1).is_some_and(|v| v.eq_ignore_ascii_case(&target))
            }),
            QueueEventType::Channel,
        )
        .await
        .map_err(|e| e.to_string())?;
        wait_for_delivery(published.event_id, "public chats list").await?;
    }
    if !crate::stores::auth_store::session_current(session_gen) {
        return Ok(());
    }
    USER_PUBLIC_CHATS
        .write()
        .retain(|id| !id.eq_ignore_ascii_case(&norm));
    Ok(())
}

// ─── NIP-28 Client-Side Moderation (kind:43 Hide Message / kind:44 Mute User) ─

/// Hydrate the signed-in user's `kind:43` hidden messages & `kind:44` muted users.
pub async fn fetch_channel_moderation_lists() {
    if !*HAS_SIGNER.peek() {
        return;
    }
    let session_gen = crate::stores::auth_store::session_generation();
    let Some(pk_hex) = crate::stores::auth_store::get_pubkey() else {
        return;
    };
    let Ok(pk) = PublicKey::parse(&pk_hex) else {
        return;
    };
    let filter = Filter::new()
        .kinds(vec![Kind::ChannelHideMessage, Kind::ChannelMuteUser])
        .author(pk)
        .limit(500);
    let Ok(events) = fetch_events_db_merge(filter, Duration::from_secs(8)).await else {
        return;
    };
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }
    let mut hidden = HIDDEN_CHANNEL_MESSAGES.peek().clone();
    let mut muted = MUTED_CHANNEL_USERS.peek().clone();
    for ev in events {
        if ev.kind == Kind::ChannelHideMessage {
            for tag in ev.tags.iter() {
                if tag.kind() == "e"
                    && let Some(id) = tag.content()
                    && let Ok(eid) = EventId::from_hex(id.trim())
                {
                    hidden.insert(eid.to_hex());
                }
            }
        } else if ev.kind == Kind::ChannelMuteUser {
            for tag in ev.tags.iter() {
                if tag.kind() == "p"
                    && let Some(p) = tag.content()
                    && let Ok(pk) = PublicKey::from_hex(p.trim())
                {
                    muted.insert(pk.to_hex());
                }
            }
        }
    }
    *HIDDEN_CHANNEL_MESSAGES.write() = hidden;
    *MUTED_CHANNEL_USERS.write() = muted;
}

/// Publish a NIP-28 `kind:43` Hide Message event (client-side moderation).
pub async fn hide_channel_message(
    message_id: &str,
    reason: Option<&str>,
) -> std::result::Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let eid = EventId::from_hex(message_id).map_err(|e| format!("Invalid message ID: {e}"))?;
    let body = serde_json::json!({
        "reason": reason.unwrap_or("Hidden by user"),
    })
    .to_string();
    let builder = EventBuilder::new(Kind::ChannelHideMessage, body).tag(Tag::event(eid));
    crate::stores::publish_queue::enqueue_builder(builder, QueueEventType::Channel)
        .await
        .map_err(|e| format!("Failed to hide message: {e}"))?;
    if crate::stores::auth_store::session_current(session_gen)
        && dioxus::core::Runtime::try_current().is_some()
    {
        HIDDEN_CHANNEL_MESSAGES
            .write()
            .insert(eid.to_hex().to_ascii_lowercase());
    }
    Ok(())
}

/// Publish a NIP-28 `kind:44` Mute User event (client-side moderation).
pub async fn mute_channel_user(
    pubkey_hex: &str,
    reason: Option<&str>,
) -> std::result::Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let pk = PublicKey::parse(pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let body = serde_json::json!({
        "reason": reason.unwrap_or("Muted in public chat"),
    })
    .to_string();
    let builder = EventBuilder::new(Kind::ChannelMuteUser, body).tag(Tag::public_key(pk));
    crate::stores::publish_queue::enqueue_builder(builder, QueueEventType::Channel)
        .await
        .map_err(|e| format!("Failed to mute user: {e}"))?;
    if crate::stores::auth_store::session_current(session_gen)
        && dioxus::core::Runtime::try_current().is_some()
    {
        MUTED_CHANNEL_USERS
            .write()
            .insert(pk.to_hex().to_ascii_lowercase());
    }
    Ok(())
}

// ─── Event ID Decoding & Relay Helpers ──────────────────────────────────────

/// Decode a `channel_id` string (`nevent1…` / `note1…` / hex) into `(EventId, relay_hints)`.
pub fn decode_channel_id(
    channel_id_str: &str,
) -> std::result::Result<(EventId, Vec<RelayUrl>), String> {
    if let Ok(nip19) = Nip19::from_bech32(channel_id_str) {
        match nip19 {
            Nip19::Event(nip19_event) => {
                return Ok((nip19_event.event_id, nip19_event.relays));
            }
            Nip19::EventId(event_id) => {
                return Ok((event_id, vec![]));
            }
            _ => {}
        }
    }

    EventId::from_hex(channel_id_str)
        .map(|id| (id, vec![]))
        .map_err(|e| format!("Invalid channel ID: {e}"))
}

/// Get the best relay URL for sending channel messages (prefers `nevent` hints,
/// then declared kind-40/41 channel relays, then a connected pool relay).
pub async fn get_channel_relay_url(
    relay_hints: &[RelayUrl],
    declared_relays: &[String],
) -> RelayUrl {
    if let Some(url) = relay_hints.first() {
        return url.clone();
    }
    if let Some(url) = compute_channel_target_relays(declared_relays, &[], &[])
        .into_iter()
        .find_map(|r| RelayUrl::parse(&r).ok())
    {
        return url;
    }
    if let Some(client) = get_client()
        && let Some((url, _)) = client.relays().await.into_iter().next()
    {
        return url;
    }
    RelayUrl::parse("wss://relay.damus.io").unwrap()
}

// ─── Publish Helpers ────────────────────────────────────────────────────────

/// Send a `kind:42` channel message with proper NIP-10 `root` + optional `reply` tags,
/// routed to the channel's target relays plus the user's NIP-65 WRITE outbox.
pub async fn send_channel_message(
    channel_id: EventId,
    relay_url: RelayUrl,
    content: &str,
    reply_to: Option<(EventId, PublicKey)>,
    channel_relays: &[String],
) -> std::result::Result<Event, String> {
    let extra_relays = channel_publish_extra_relays(Some(&relay_url), channel_relays);
    let mut builder = EventBuilder::new(Kind::ChannelMessage, content)
        .tag(Tag::from(nostr::nips::nip10::Nip10Tag::Event {
            id: channel_id,
            relay_hint: Some(relay_url.clone()),
            marker: Some(nostr::nips::nip10::Marker::Root),
            public_key: None,
        }))
        .tags(build_custom_emoji_tags(content));

    if let Some((reply_eid, reply_author)) = reply_to {
        builder = builder
            .tag(Tag::from(nostr::nips::nip10::Nip10Tag::Event {
                id: reply_eid,
                relay_hint: Some(relay_url),
                marker: Some(nostr::nips::nip10::Marker::Reply),
                public_key: Some(reply_author),
            }))
            .tag(Tag::public_key(reply_author));
    }

    let event = crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
        builder,
        QueueEventType::Channel,
        &extra_relays,
    )
    .await
    .map_err(|e| format!("Failed to sign: {e}"))?;
    Ok(event)
}

/// Publish a NIP-25 `kind:7` reaction on a channel message, routed to the
/// channel's target relays plus the user's NIP-65 WRITE outbox.
pub async fn send_channel_reaction(
    message: &Event,
    emoji: &str,
    channel_relays: &[String],
) -> std::result::Result<Event, String> {
    let extra_relays = channel_publish_extra_relays(None, channel_relays);
    let builder = EventBuilder::new(Kind::Reaction, emoji)
        .tag(Tag::event(message.id))
        .tag(Tag::public_key(message.pubkey))
        .tag(Tag::custom("k", vec![Kind::ChannelMessage.as_u16().to_string()]));
    crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
        builder,
        QueueEventType::Channel,
        &extra_relays,
    )
    .await
    .map_err(|e| format!("Failed to react: {e}"))
}

fn build_channel_json(
    name: &str,
    about: &str,
    picture: &str,
    relays: &[String],
) -> std::result::Result<String, String> {
    let mut map = serde_json::Map::new();
    map.insert(
        "name".to_string(),
        serde_json::Value::String(name.trim().to_string()),
    );
    if !about.trim().is_empty() {
        map.insert(
            "about".to_string(),
            serde_json::Value::String(about.trim().to_string()),
        );
    }
    if !picture.trim().is_empty() {
        let parsed = Url::parse(picture.trim()).map_err(|e| format!("Invalid picture URL: {e}"))?;
        map.insert(
            "picture".to_string(),
            serde_json::Value::String(parsed.to_string()),
        );
    }
    let clean_relays: Vec<serde_json::Value> = relays
        .iter()
        .map(|r| r.trim())
        .filter(|r| r.starts_with("wss://") || r.starts_with("ws://"))
        .map(|r| serde_json::Value::String(r.to_string()))
        .collect();
    if !clean_relays.is_empty() {
        map.insert("relays".to_string(), serde_json::Value::Array(clean_relays));
    }
    Ok(serde_json::Value::Object(map).to_string())
}

/// Create a new NIP-28 `kind:40` channel with optional categories (`t` tags) & relays,
/// and automatically add it to the creator's `kind:10005` Public Chats list.
pub async fn create_channel(
    name: &str,
    about: &str,
    picture: &str,
    relays: &[String],
    categories: &[String],
) -> std::result::Result<Event, String> {
    let json = build_channel_json(name, about, picture, relays)?;
    let mut builder = EventBuilder::new(Kind::ChannelCreation, json);
    for cat in categories {
        let clean = cat.trim().trim_start_matches('#').to_ascii_lowercase();
        if !clean.is_empty() {
            builder = builder.tag(Tag::hashtag(clean));
        }
    }
    let extra_relays = channel_publish_extra_relays(None, relays);
    let event = crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
        builder,
        QueueEventType::Channel,
        &extra_relays,
    )
    .await
    .map_err(|e| format!("Failed to sign: {e}"))?;

    if let Some(ch) = parse_channel_creation(&event) {
        cache_channel(ch);
    }
    let _ = join_public_chat(&event.id.to_hex(), relays.first().map(String::as_str)).await;
    Ok(event)
}

/// Publish a creator-signed `kind:41` channel metadata update.
pub async fn update_channel_metadata(
    channel_id: EventId,
    relay_hint: Option<&str>,
    name: &str,
    about: &str,
    picture: &str,
    relays: &[String],
    categories: &[String],
) -> std::result::Result<ChannelMetadataUpdate, String> {
    let json = build_channel_json(name, about, picture, relays)?;
    let e_tag = channel_e_tag(&channel_id.to_hex(), relay_hint)?;
    let mut builder = EventBuilder::new(Kind::ChannelMetadata, json).tag(e_tag);
    for cat in categories {
        let clean = cat.trim().trim_start_matches('#').to_ascii_lowercase();
        if !clean.is_empty() {
            builder = builder.tag(Tag::hashtag(clean));
        }
    }
    let extra_relays = channel_publish_extra_relays(None, relays);
    let event = crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
        builder,
        QueueEventType::Channel,
        &extra_relays,
    )
    .await
    .map_err(|e| format!("Failed to update channel metadata: {e}"))?;

    let meta = ChannelMetadataUpdate {
        channel_id: channel_id.to_hex(),
        name: (!name.trim().is_empty()).then(|| name.trim().to_string()),
        about: (!about.trim().is_empty()).then(|| about.trim().to_string()),
        picture: (!picture.trim().is_empty()).then(|| picture.trim().to_string()),
        relays: relays
            .iter()
            .map(|r| r.trim().to_string())
            .filter(|r| r.starts_with("wss://") || r.starts_with("ws://"))
            .collect(),
        categories: categories
            .iter()
            .map(|c| c.trim().trim_start_matches('#').to_ascii_lowercase())
            .filter(|c| !c.is_empty())
            .collect(),
        updated_at: event.created_at.as_secs(),
    };
    cache_channel_metadata(meta.clone());
    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    #[test]
    fn parses_channel_creation_with_relays_and_categories() {
        let keys = Keys::generate();
        let content = serde_json::json!({
            "name": "Rust Nostr",
            "about": "Building on Nostr in Rust",
            "picture": "https://example.com/icon.png",
            "relays": ["wss://relay.damus.io", "invalid://skip"]
        })
        .to_string();
        let ev = EventBuilder::new(Kind::ChannelCreation, content)
            .tag(Tag::hashtag("rust"))
            .tag(Tag::hashtag("#Nostr"))
            .tag(Tag::hashtag("rust"))
            .finalize(&keys)
            .unwrap();
        let ch = parse_channel_creation(&ev).expect("should parse kind 40");
        assert_eq!(ch.name.as_deref(), Some("Rust Nostr"));
        assert_eq!(ch.about.as_deref(), Some("Building on Nostr in Rust"));
        assert_eq!(ch.relays, vec!["wss://relay.damus.io".to_string()]);
        assert_eq!(ch.categories, vec!["rust".to_string(), "nostr".to_string()]);
    }

    #[test]
    fn rejects_non_creator_metadata_update() {
        let creator = Keys::generate();
        let attacker = Keys::generate();
        let ch_id = EventId::from_byte_array([0u8; 32]);
        let ev = EventBuilder::new(Kind::ChannelMetadata, r#"{"name":"Hijacked"}"#)
            .tag(Tag::event(ch_id))
            .finalize(&attacker)
            .unwrap();
        assert!(parse_channel_metadata(&ev, &creator.public_key().to_hex()).is_none());
    }

    #[test]
    fn extracts_reply_target_ignoring_channel_root() {
        let keys = Keys::generate();
        let channel_id = EventId::from_byte_array([0u8; 32]);
        let reply_id = EventId::from_slice(&[7u8; 32]).unwrap();
        let ev = EventBuilder::new(Kind::ChannelMessage, "Agreed!")
            .tag(Tag::parse(["e", &channel_id.to_hex(), "", "root"]).unwrap())
            .tag(Tag::parse(["e", &reply_id.to_hex(), "", "reply"]).unwrap())
            .finalize(&keys)
            .unwrap();
        assert_eq!(
            extract_reply_target(&ev, &channel_id.to_hex()).as_deref(),
            Some(reply_id.to_hex().as_str())
        );
    }

    #[test]
    fn extract_reply_target_excludes_mention_markers_and_malformed_hex() {
        let keys = Keys::generate();
        let channel_id = EventId::from_byte_array([1u8; 32]);
        let mentioned_id = EventId::from_byte_array([2u8; 32]);
        let mention_only = EventBuilder::new(Kind::ChannelMessage, "See this note")
            .tag(Tag::parse(["e", &channel_id.to_hex(), "", "root"]).unwrap())
            .tag(Tag::parse(["e", &mentioned_id.to_hex(), "", "mention"]).unwrap())
            .finalize(&keys)
            .unwrap();
        assert_eq!(extract_reply_target(&mention_only, &channel_id.to_hex()), None);

        let malformed_reply = EventBuilder::new(Kind::ChannelMessage, "bad tag")
            .tag(Tag::parse(["e", &channel_id.to_hex(), "", "root"]).unwrap())
            .tag(Tag::parse(["e", "not-64-hex", "", "reply"]).unwrap())
            .finalize(&keys)
            .unwrap();
        assert_eq!(
            extract_reply_target(&malformed_reply, &channel_id.to_hex()),
            None
        );

        let malformed_meta = EventBuilder::new(Kind::ChannelMetadata, r#"{"name":"Bad"}"#)
            .tag(Tag::parse(["e", "short-hex"]).unwrap())
            .finalize(&keys)
            .unwrap();
        assert!(parse_channel_metadata(&malformed_meta, &keys.public_key().to_hex()).is_none());
    }

    #[test]
    fn parses_channel_reaction_using_last_e_tag_and_normalizes_content() {
        let keys = Keys::generate();
        let channel_id = EventId::from_byte_array([1u8; 32]);
        let msg_id = EventId::from_byte_array([2u8; 32]);

        // Empty / "+" normalize to heart and prefer the LAST e tag per NIP-25.
        let plus = EventBuilder::new(Kind::Reaction, "+")
            .tag(Tag::event(channel_id))
            .tag(Tag::event(msg_id))
            .finalize(&keys)
            .unwrap();
        let (target, emoji, author) = parse_channel_reaction(&plus).expect("should parse +");
        assert_eq!(target, msg_id.to_hex());
        assert_eq!(emoji, "❤️");
        assert_eq!(author, keys.public_key().to_hex());

        let empty = EventBuilder::new(Kind::Reaction, "")
            .tag(Tag::event(msg_id))
            .finalize(&keys)
            .unwrap();
        assert_eq!(
            parse_channel_reaction(&empty).map(|(_, e, _)| e).as_deref(),
            Some("❤️")
        );

        // "-" dislikes are skipped; custom emoji / shortcodes are preserved.
        let dislike = EventBuilder::new(Kind::Reaction, "-")
            .tag(Tag::event(msg_id))
            .finalize(&keys)
            .unwrap();
        assert!(parse_channel_reaction(&dislike).is_none());

        let fire = EventBuilder::new(Kind::Reaction, "🔥")
            .tag(Tag::event(msg_id))
            .finalize(&keys)
            .unwrap();
        assert_eq!(
            parse_channel_reaction(&fire).map(|(_, e, _)| e).as_deref(),
            Some("🔥")
        );

        let custom = EventBuilder::new(Kind::Reaction, ":shaka:")
            .tag(Tag::event(msg_id))
            .finalize(&keys)
            .unwrap();
        assert_eq!(
            parse_channel_reaction(&custom).map(|(_, e, _)| e).as_deref(),
            Some(":shaka:")
        );
    }

    #[test]
    fn compute_channel_target_relays_merges_hints_declared_and_user_relays_with_cap() {
        let hints = vec![
            "wss://hint.example/".to_string(),
            "ws://remote.insecure.example".to_string(),
            "https://not-ws.example".to_string(),
        ];
        let declared = vec![
            "wss://hint.example".to_string(),
            "  wss://channel.example/  ".to_string(),
            "ws://localhost:7777".to_string(),
        ];
        let user = vec![
            "wss://channel.example".to_string(),
            "wss://user-read.example/".to_string(),
        ];
        let merged = compute_channel_target_relays(&hints, &declared, &user);
        assert_eq!(
            merged,
            vec![
                "wss://hint.example".to_string(),
                "wss://channel.example".to_string(),
                "ws://localhost:7777".to_string(),
                "wss://user-read.example".to_string(),
            ]
        );

        // Untrusted channel relays are capped at MAX_CHANNEL_RELAYS while user baseline relays survive.
        let many_declared: Vec<String> = (0..15)
            .map(|i| format!("wss://declared-{i}.example"))
            .collect();
        let bounded = compute_channel_target_relays(&[], &many_declared, &user);
        assert_eq!(bounded.len(), MAX_CHANNEL_RELAYS + user.len());
        assert!(bounded.contains(&"wss://user-read.example".to_string()));
    }

    #[test]
    fn targeted_fetch_and_publish_relays_include_nevent_hints_and_declared_relays() {
        let channel_id = EventId::from_byte_array([9u8; 32]);
        let filter = channel_messages_filter_until(channel_id, 50, None);
        let relays = vec![
            "wss://custom-room.example/".to_string(),
            "wss://custom-room.example".to_string(),
            "http://bad.example".to_string(),
        ];
        let targets = build_channel_fetch_targets(&relays, &filter);
        assert_eq!(targets.len(), 1);
        assert_eq!(
            targets[0].0,
            RelayUrl::parse("wss://custom-room.example").unwrap()
        );
        assert_eq!(targets[0].1.len(), 1);

        let primary = RelayUrl::parse("wss://hint-room.example").unwrap();
        let publish_extra = channel_publish_extra_relays(Some(&primary), &relays);
        assert_eq!(
            publish_extra,
            vec![
                "wss://hint-room.example".to_string(),
                "wss://custom-room.example".to_string(),
            ]
        );
    }

    #[test]
    fn retain_view_relays_exempts_channel_relays_until_released() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(dioxus::core::ScopeId::ROOT, || {
            let urls = vec!["wss://channel-retain-guard.example".to_string()];
            let canonical =
                HashSet::from(["wss://channel-retain-guard.example/".to_string()]);
            assert!(
                crate::stores::relay::room_relays::active_view_relay_urls().is_disjoint(&canonical)
            );
            crate::stores::relay::room_relays::retain_view_relays(&urls);
            assert!(
                crate::stores::relay::room_relays::active_view_relay_urls().is_superset(&canonical)
            );
            crate::stores::relay::room_relays::release_view_relays(&urls);
            assert!(
                crate::stores::relay::room_relays::active_view_relay_urls().is_disjoint(&canonical)
            );
        });
    }

    #[test]
    fn stale_session_generation_blocks_user_public_chats_write() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(dioxus::core::ScopeId::ROOT, || {
            reset_account_state();
            let current_gen = crate::stores::auth_store::session_generation();
            let stale_gen = current_gen.wrapping_add(1);
            let leaked = vec![EventId::from_byte_array([0xab; 32]).to_hex()];

            assert!(commit_user_public_chats_if_current(stale_gen, &leaked).is_err());
            assert!(USER_PUBLIC_CHATS.peek().is_empty());
            assert!(!*USER_PUBLIC_CHATS_LOADED.peek());

            assert!(commit_user_public_chats_if_current(current_gen, &leaked).is_ok());
            assert_eq!(*USER_PUBLIC_CHATS.peek(), leaked);
            assert!(*USER_PUBLIC_CHATS_LOADED.peek());

            reset_account_state();
        });
    }
}
