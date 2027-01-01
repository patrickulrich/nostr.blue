//! Lightweight opt-in NIP-29 (`kind 10009`) & NIP-28 (`kind 10005`) unified
//! inbox bridge for `/dms`.
//!
//! Strictly gated on:
//! 1. `HAS_SIGNER && USER_RELAYS_APPLIED` (`relay::wait_for_user_relays`)
//! 2. Explicit user opt-in via `DM_PREFS.enabled_chat_feeds` (`ChatFeedType::Nip29`
//!    or `ChatFeedType::Nip28`, both OFF by default).
//!
//! Zero static dependency on `nostrblue-social-spaces` so `chunk:social_spaces`
//! never leaks into `main.wasm`; clicking any projected row opens the lazy
//! `GroupWorkspaceEmbedded` or `ChatWorkspaceEmbedded` split-chunk wrapper.

use std::collections::{BTreeMap, HashMap, HashSet};

use base64::Engine as _;
use dioxus::prelude::*;
use nostr::event::{EventId, Kind};
use nostr::filter::{Filter, SingleLetterTag};
use nostr::key::PublicKey;
use nostr::types::url::RelayUrl;
use nostrblue_core::lifecycle::UnifiedChatRow;
use nostrblue_core::route_paths;
use nostrblue_protocol::CompactSortExt;
use nostrblue_protocol::messaging_types::{
    ChatFeedType, Nip29InboxMode, UnifiedChatAvatar, UnifiedChatBucket, UnifiedChatId,
    sanitize_chat_preview,
};

use crate::stores::entity_store::EntityStoreExt;
use crate::stores::social::dms;
use crate::stores::{auth_store, nostr_client, relay};

const KIND_USER_GROUPS_LIST: u16 = 10009;
const KIND_GROUP_METADATA: u16 = 39000;
const KIND_GROUP_CHAT: u16 = 9;
const MAX_BRIDGE_ROOMS: usize = 30;

/// Projected summary of a joined NIP-29 relay group for the unified `/dms` inbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Nip29InboxGroup {
    pub relay_url: String,
    pub group_id: String,
    pub name: String,
    pub picture: Option<String>,
    pub last_activity_ts: u64,
    pub last_preview: String,
    pub last_sender_pubkey: Option<String>,
    pub unread_count: u32,
}

/// Projected summary of a joined NIP-28 public channel for the unified `/dms` inbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Nip28InboxChannel {
    pub channel_id: String,
    pub name: String,
    pub picture: Option<String>,
    pub last_activity_ts: u64,
    pub last_preview: String,
    pub last_sender_pubkey: Option<String>,
    pub unread_count: u32,
}

/// Joined NIP-29 relay groups fetched when `ChatFeedType::Nip29` is enabled.
pub static SPACES_INBOX_GROUPS: GlobalSignal<Vec<Nip29InboxGroup>> = Signal::global(Vec::new);

/// Joined NIP-28 public channels fetched when `ChatFeedType::Nip28` is enabled.
pub static SPACES_INBOX_CHANNELS: GlobalSignal<Vec<Nip28InboxChannel>> = Signal::global(Vec::new);

/// Monotonic revision bumped whenever `SPACES_INBOX_GROUPS` or `SPACES_INBOX_CHANNELS` changes.
pub static SPACES_INBOX_REVISION: GlobalSignal<u64> = Signal::global(|| 0);

/// True while an opt-in spaces inbox refresh is in flight.
pub static SPACES_INBOX_LOADING: GlobalSignal<bool> = Signal::global(|| false);

fn bump_revision() {
    if dioxus::core::Runtime::try_current().is_some() {
        SPACES_INBOX_REVISION.with_mut(|r| *r = r.wrapping_add(1));
    }
}

/// Clear all opt-in NIP-29/NIP-28 inbox bridge state on logout / account switch.
pub fn reset() {
    *SPACES_INBOX_GROUPS.write() = Vec::new();
    *SPACES_INBOX_CHANNELS.write() = Vec::new();
    *SPACES_INBOX_LOADING.write() = false;
    *SPACES_INBOX_REVISION.write() = 0;
}

/// Canonical room key for a NIP-29 relay group read/pin/mute/archive cursor.
pub fn nip29_room_key(relay_url: &str, group_id: &str) -> String {
    format!(
        "nip29:{}:{}",
        normalize_relay_url(relay_url),
        group_id.trim()
    )
}

/// Canonical room key for a NIP-28 public channel read/pin/mute/archive cursor.
pub fn nip28_room_key(channel_id: &str) -> String {
    format!("nip28:{}", channel_id.trim().to_ascii_lowercase())
}

fn normalize_relay_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_ascii_lowercase()
}

fn encode_relay_url(url: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(url.as_bytes())
}

fn relay_host_label(relay_url: &str) -> String {
    relay_url
        .trim()
        .strip_prefix("wss://")
        .or_else(|| relay_url.trim().strip_prefix("ws://"))
        .unwrap_or(relay_url.trim())
        .trim_end_matches('/')
        .to_string()
}

/// Return all joined NIP-29 groups hosted on `relay_url` (for `GroupedByRelay` folder view).
pub fn groups_for_relay_tracked(relay_url: &str) -> Vec<Nip29InboxGroup> {
    let norm = normalize_relay_url(relay_url);
    let now = crate::platform::timestamp::now_secs();
    let mut out: Vec<Nip29InboxGroup> = SPACES_INBOX_GROUPS
        .read()
        .iter()
        .filter(|g| normalize_relay_url(&g.relay_url) == norm)
        .cloned()
        .map(|mut g| {
            g.last_activity_ts =
                crate::stores::social::unified_messages::clamp_inbox_activity_ts(
                    g.last_activity_ts,
                    now,
                );
            g
        })
        .collect();
    out.sort_compact_by(|a, b| {
        b.last_activity_ts
            .cmp(&a.last_activity_ts)
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

/// Mark a NIP-29 group read in `DM_LAST_READ` and clear its local unread badge.
pub fn mark_nip29_group_read(relay_url: &str, group_id: &str) {
    let norm = normalize_relay_url(relay_url);
    let newest = SPACES_INBOX_GROUPS
        .peek()
        .iter()
        .find(|g| normalize_relay_url(&g.relay_url) == norm && g.group_id == group_id)
        .map(|g| g.last_activity_ts)
        .unwrap_or(0);
    dms::mark_room_key_read(&nip29_room_key(relay_url, group_id), newest);
    let mut changed = false;
    SPACES_INBOX_GROUPS.with_mut(|list| {
        for g in list.iter_mut() {
            if normalize_relay_url(&g.relay_url) == norm
                && g.group_id == group_id
                && g.unread_count != 0
            {
                g.unread_count = 0;
                changed = true;
            }
        }
    });
    if changed {
        bump_revision();
    }
}

/// Mark a NIP-28 channel read in `DM_LAST_READ` and clear its local unread badge.
pub fn mark_nip28_channel_read(channel_id: &str) {
    let norm = channel_id.trim().to_ascii_lowercase();
    let newest = SPACES_INBOX_CHANNELS
        .peek()
        .iter()
        .find(|c| c.channel_id.eq_ignore_ascii_case(&norm))
        .map(|c| c.last_activity_ts)
        .unwrap_or(0);
    dms::mark_room_key_read(&nip28_room_key(&norm), newest);
    let mut changed = false;
    SPACES_INBOX_CHANNELS.with_mut(|list| {
        for c in list.iter_mut() {
            if c.channel_id.eq_ignore_ascii_case(&norm) && c.unread_count != 0 {
                c.unread_count = 0;
                changed = true;
            }
        }
    });
    if changed {
        bump_revision();
    }
}

/// Sync opt-in NIP-29 (`kind 10009`) and/or NIP-28 (`kind 10005`) rooms into
/// the unified inbox bridge. Completely silent no-op when neither feed is enabled.
pub async fn sync_enabled_spaces() {
    let want_nip29 = dms::is_feed_enabled_peek(ChatFeedType::Nip29);
    let want_nip28 = dms::is_feed_enabled_peek(ChatFeedType::Nip28);
    if !want_nip29 && !want_nip28 {
        if !SPACES_INBOX_GROUPS.peek().is_empty() || !SPACES_INBOX_CHANNELS.peek().is_empty() {
            *SPACES_INBOX_GROUPS.write() = Vec::new();
            *SPACES_INBOX_CHANNELS.write() = Vec::new();
            bump_revision();
        }
        return;
    }

    if !*nostr_client::HAS_SIGNER.peek() || !*relay::USER_RELAYS_APPLIED.peek() {
        return;
    }
    if *SPACES_INBOX_LOADING.peek() {
        return;
    }
    let session_gen = auth_store::session_generation();
    let Some(our_pk_hex) = auth_store::get_pubkey() else {
        return;
    };
    let Ok(our_pk) = PublicKey::parse(&our_pk_hex) else {
        return;
    };
    let Some(client) = nostr_client::get_client() else {
        return;
    };

    *SPACES_INBOX_LOADING.write() = true;

    if want_nip29 {
        if let Ok(groups) = fetch_nip29_inbox_groups(&client, our_pk, &our_pk_hex).await
            && auth_store::session_current(session_gen)
        {
            *SPACES_INBOX_GROUPS.write() = groups;
            bump_revision();
        }
    } else if !SPACES_INBOX_GROUPS.peek().is_empty() {
        *SPACES_INBOX_GROUPS.write() = Vec::new();
        bump_revision();
    }

    if want_nip28 {
        if let Ok(channels) = fetch_nip28_inbox_channels(&client, our_pk, &our_pk_hex).await
            && auth_store::session_current(session_gen)
        {
            *SPACES_INBOX_CHANNELS.write() = channels;
            bump_revision();
        }
    } else if !SPACES_INBOX_CHANNELS.peek().is_empty() {
        *SPACES_INBOX_CHANNELS.write() = Vec::new();
        bump_revision();
    }

    if auth_store::session_current(session_gen) {
        *SPACES_INBOX_LOADING.write() = false;
    }
}

async fn fetch_nip29_inbox_groups(
    client: &nostr_sdk::prelude::Client,
    our_pk: PublicKey,
    our_hex: &str,
) -> Result<Vec<Nip29InboxGroup>, String> {
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_USER_GROUPS_LIST))
        .author(our_pk)
        .limit(1);
    let events = nostr_client::fetch_with_client(
        client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Ui,
    )
    .await
    .map_err(|e| format!("Failed fetching kind 10009 list: {e}"))?;

    let Some(list_ev) = events.into_iter().max_by_key(|e| e.created_at) else {
        return Ok(Vec::new());
    };

    let mut raw_entries: Vec<(String, String, Option<String>)> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut collect_tag = |parts: &[String]| {
        if parts.first().map(String::as_str) == Some("group")
            && let (Some(gid), Some(relay_raw)) = (parts.get(1), parts.get(2))
        {
            let gid_clean = gid.trim().to_string();
            let relay_clean = normalize_relay_url(relay_raw);
            if !gid_clean.is_empty()
                && (relay_clean.starts_with("wss://") || relay_clean.starts_with("ws://"))
                && seen.insert((relay_clean.clone(), gid_clean.clone()))
            {
                let hint_name = parts
                    .get(3)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                raw_entries.push((relay_clean, gid_clean, hint_name));
            }
        }
    };

    for tag in list_ev.tags.iter() {
        collect_tag(tag.as_slice());
    }
    if !list_ev.content.trim().is_empty()
        && let Ok(private_tags) =
            nostrblue_core::utils::self_encrypt::decrypt_from_self_signer::<Vec<Vec<String>>>(
                &list_ev.content,
            )
            .await
    {
        for tag in &private_tags {
            collect_tag(tag);
        }
    }

    raw_entries.truncate(MAX_BRIDGE_ROOMS);
    if raw_entries.is_empty() {
        return Ok(Vec::new());
    }

    let mut by_relay: BTreeMap<String, Vec<(String, Option<String>)>> = BTreeMap::new();
    for (relay_url, gid, hint) in raw_entries {
        by_relay.entry(relay_url).or_default().push((gid, hint));
    }

    let target_urls: Vec<String> = by_relay.keys().cloned().collect();
    let connected = relay::coverage::ensure_gossip_relays_connected(client, &target_urls).await;
    let connected_set: HashSet<String> = connected
        .iter()
        .map(|u| normalize_relay_url(u.as_str()))
        .collect();

    let mut meta_targets: Vec<(RelayUrl, Vec<Filter>)> = Vec::new();
    let mut msg_targets: Vec<(RelayUrl, Vec<Filter>)> = Vec::new();
    let d_tag = SingleLetterTag::from_char('d').expect("d is ASCII");
    let h_tag = SingleLetterTag::from_char('h').expect("h is ASCII");

    for (relay_url, entries) in &by_relay {
        if !connected_set.contains(relay_url) {
            continue;
        }
        let Ok(parsed_url) = RelayUrl::parse(relay_url) else {
            continue;
        };
        let gids: Vec<String> = entries.iter().map(|(g, _)| g.clone()).collect();
        meta_targets.push((
            parsed_url.clone(),
            vec![
                Filter::new()
                    .kind(Kind::Custom(KIND_GROUP_METADATA))
                    .custom_tags(d_tag, gids.clone())
                    .limit(gids.len().max(1)),
            ],
        ));
        let per_group_filters: Vec<Filter> = gids
            .into_iter()
            .map(|g| {
                Filter::new()
                    .kind(Kind::Custom(KIND_GROUP_CHAT))
                    .custom_tag(h_tag, g)
                    .limit(15)
            })
            .collect();
        msg_targets.push((parsed_url, per_group_filters));
    }

    let meta_events = if !meta_targets.is_empty() {
        nostr_client::fetch_with_client(
            client,
            nostr_client::FetchTarget::Targeted(meta_targets),
            nostr_client::FetchProfile::Ui,
        )
        .await
        .unwrap_or_default()
    } else {
        Vec::new()
    };

    let msg_events = if !msg_targets.is_empty() {
        nostr_client::fetch_with_client(
            client,
            nostr_client::FetchTarget::Targeted(msg_targets),
            nostr_client::FetchProfile::Ui,
        )
        .await
        .unwrap_or_default()
    } else {
        Vec::new()
    };

    // Index metadata by group_id (`d` tag)
    let mut meta_by_gid: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    for ev in &meta_events {
        let gid = ev
            .tags
            .iter()
            .find(|t| t.as_slice().first().map(String::as_str) == Some("d"))
            .and_then(|t| t.as_slice().get(1))
            .map(|s| s.trim().to_string());
        if let Some(gid) = gid {
            let name = ev
                .tags
                .iter()
                .find(|t| t.as_slice().first().map(String::as_str) == Some("name"))
                .and_then(|t| t.as_slice().get(1))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let picture = ev
                .tags
                .iter()
                .find(|t| t.as_slice().first().map(String::as_str) == Some("picture"))
                .and_then(|t| t.as_slice().get(1))
                .map(|s| s.trim().to_string())
                .filter(|s| crate::utils::validation::is_public_media_url(s));
            meta_by_gid.insert(gid, (name, picture));
        }
    }

    // Index messages by group_id (`h` tag)
    let mut msgs_by_gid: HashMap<String, Vec<&nostr::event::Event>> = HashMap::new();
    for ev in &msg_events {
        if let Some(gid) = ev
            .tags
            .iter()
            .find(|t| t.as_slice().first().map(String::as_str) == Some("h"))
            .and_then(|t| t.as_slice().get(1))
            .map(|s| s.trim().to_string())
        {
            msgs_by_gid.entry(gid).or_default().push(ev);
        }
    }

    let read_map = dms::DM_LAST_READ.resolve().snapshot_entries();
    let now = crate::platform::timestamp::now_secs();
    let mut results = Vec::new();

    for (relay_url, entries) in by_relay {
        for (gid, hint_name) in entries {
            let (meta_name, picture) = meta_by_gid.get(&gid).cloned().unwrap_or((None, None));
            let name = meta_name
                .or(hint_name)
                .unwrap_or_else(|| gid.clone());
            let mut room_msgs = msgs_by_gid.remove(&gid).unwrap_or_default();
            room_msgs.sort_compact_by_key(|e| e.created_at.as_secs());

            let rk = nip29_room_key(&relay_url, &gid);
            let last_read = read_map.get(&rk).copied().unwrap_or(0);
            let unread_count = room_msgs
                .iter()
                .filter(|e| {
                    !e.pubkey.to_hex().eq_ignore_ascii_case(our_hex)
                        && dms::is_countable_unread_ts_pub(e.created_at.as_secs(), last_read, now)
                })
                .count() as u32;

            let (last_activity_ts, last_preview, last_sender_pubkey) =
                if let Some(last) = room_msgs.last() {
                    (
                        crate::stores::social::unified_messages::clamp_inbox_activity_ts(
                            last.created_at.as_secs(),
                            now,
                        ),
                        sanitize_chat_preview(&last.content, 100),
                        Some(last.pubkey.to_hex()),
                    )
                } else {
                    (0, format!("NIP-29 · {}", relay_host_label(&relay_url)), None)
                };

            results.push(Nip29InboxGroup {
                relay_url: relay_url.clone(),
                group_id: gid,
                name,
                picture,
                last_activity_ts,
                last_preview,
                last_sender_pubkey,
                unread_count,
            });
        }
    }

    Ok(results)
}

async fn fetch_nip28_inbox_channels(
    client: &nostr_sdk::prelude::Client,
    our_pk: PublicKey,
    our_hex: &str,
) -> Result<Vec<Nip28InboxChannel>, String> {
    let filter = Filter::new()
        .kind(Kind::PublicChats)
        .author(our_pk)
        .limit(1);
    let events = nostr_client::fetch_with_client(
        client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Ui,
    )
    .await
    .map_err(|e| format!("Failed fetching kind 10005 list: {e}"))?;

    let Some(list_ev) = events.into_iter().max_by_key(|e| e.created_at) else {
        return Ok(Vec::new());
    };

    let mut ids: Vec<EventId> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut collect_tag = |parts: &[String]| {
        if parts.first().map(String::as_str) == Some("e")
            && let Some(raw_id) = parts.get(1)
            && let Ok(eid) = EventId::from_hex(raw_id.trim())
        {
            let norm = eid.to_hex();
            if seen.insert(norm) {
                ids.push(eid);
            }
        }
    };
    for tag in list_ev.tags.iter() {
        collect_tag(tag.as_slice());
    }
    if !list_ev.content.trim().is_empty()
        && let Ok(private_tags) =
            nostrblue_core::utils::self_encrypt::decrypt_from_self_signer::<Vec<Vec<String>>>(
                &list_ev.content,
            )
            .await
    {
        for tag in &private_tags {
            collect_tag(tag);
        }
    }

    ids.truncate(MAX_BRIDGE_ROOMS);
    if ids.is_empty() {
        return Ok(Vec::new());
    }

    let creation_filter = Filter::new()
        .kind(Kind::ChannelCreation)
        .ids(ids.clone())
        .limit(ids.len());
    let meta_filter = Filter::new()
        .kind(Kind::ChannelMetadata)
        .events(ids.clone())
        .limit(ids.len() * 2);
    let msg_filter = Filter::new()
        .kind(Kind::ChannelMessage)
        .events(ids.clone())
        .limit(ids.len() * 10);

    let combined = nostr_client::fetch_with_client(
        client,
        nostr_client::FetchTarget::Auto(vec![creation_filter, meta_filter, msg_filter]),
        nostr_client::FetchProfile::Ui,
    )
    .await
    .unwrap_or_default();

    let mut creator_by_ch: HashMap<String, String> = HashMap::new();
    let mut info_by_ch: HashMap<String, (Option<String>, Option<String>, u64)> = HashMap::new();
    let mut msgs_by_ch: HashMap<String, Vec<&nostr::event::Event>> = HashMap::new();

    for ev in &combined {
        if ev.kind == Kind::ChannelCreation {
            let cid = ev.id.to_hex();
            creator_by_ch.insert(cid.clone(), ev.pubkey.to_hex());
            let (name, pic) = parse_nip28_json_meta(&ev.content);
            info_by_ch
                .entry(cid)
                .or_insert((name, pic, ev.created_at.as_secs()));
        }
    }
    for ev in &combined {
        if ev.kind == Kind::ChannelMetadata
            && let Some(cid) = ev
                .tags
                .iter()
                .find(|t| t.as_slice().first().map(String::as_str) == Some("e"))
                .and_then(|t| t.as_slice().get(1))
                .map(|s| s.trim().to_ascii_lowercase())
            && creator_by_ch
                .get(&cid)
                .is_none_or(|creator| creator.eq_ignore_ascii_case(&ev.pubkey.to_hex()))
        {
            let ts = ev.created_at.as_secs();
            let existing_ts = info_by_ch.get(&cid).map(|x| x.2).unwrap_or(0);
            if ts >= existing_ts {
                let (name, pic) = parse_nip28_json_meta(&ev.content);
                let prev = info_by_ch.get(&cid).cloned();
                info_by_ch.insert(
                    cid,
                    (
                        name.or_else(|| prev.as_ref().and_then(|p| p.0.clone())),
                        pic.or_else(|| prev.as_ref().and_then(|p| p.1.clone())),
                        ts,
                    ),
                );
            }
        } else if ev.kind == Kind::ChannelMessage
            && let Some(cid) = ev
                .tags
                .iter()
                .find(|t| {
                    t.as_slice().first().map(String::as_str) == Some("e")
                        && t.as_slice().get(3).map(String::as_str) == Some("root")
                })
                .or_else(|| {
                    ev.tags
                        .iter()
                        .find(|t| t.as_slice().first().map(String::as_str) == Some("e"))
                })
                .and_then(|t| t.as_slice().get(1))
                .map(|s| s.trim().to_ascii_lowercase())
        {
            msgs_by_ch.entry(cid).or_default().push(ev);
        }
    }

    let read_map = dms::DM_LAST_READ.resolve().snapshot_entries();
    let now = crate::platform::timestamp::now_secs();
    let mut out = Vec::with_capacity(ids.len());

    for eid in ids {
        let cid = eid.to_hex();
        let (meta_name, picture, _) = info_by_ch.get(&cid).cloned().unwrap_or((None, None, 0));
        let name = meta_name.unwrap_or_else(|| {
            let short = &cid[..cid.len().min(8)];
            format!("Channel #{short}")
        });
        let mut ch_msgs = msgs_by_ch.remove(&cid).unwrap_or_default();
        ch_msgs.sort_compact_by_key(|e| e.created_at.as_secs());

        let rk = nip28_room_key(&cid);
        let last_read = read_map.get(&rk).copied().unwrap_or(0);
        let unread_count = ch_msgs
            .iter()
            .filter(|e| {
                !e.pubkey.to_hex().eq_ignore_ascii_case(our_hex)
                    && dms::is_countable_unread_ts_pub(e.created_at.as_secs(), last_read, now)
            })
            .count() as u32;

        let (last_activity_ts, last_preview, last_sender_pubkey) =
            if let Some(last) = ch_msgs.last() {
                (
                    crate::stores::social::unified_messages::clamp_inbox_activity_ts(
                        last.created_at.as_secs(),
                        now,
                    ),
                    sanitize_chat_preview(&last.content, 100),
                    Some(last.pubkey.to_hex()),
                )
            } else {
                (0, "Public NIP-28 channel".to_string(), None)
            };

        out.push(Nip28InboxChannel {
            channel_id: cid,
            name,
            picture,
            last_activity_ts,
            last_preview,
            last_sender_pubkey,
            unread_count,
        });
    }

    Ok(out)
}

fn parse_nip28_json_meta(raw: &str) -> (Option<String>, Option<String>) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return (None, None);
    };
    let name = val
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let pic = val
        .get("picture")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| crate::utils::validation::is_public_media_url(s))
        .map(str::to_string);
    (name, pic)
}

/// Project currently cached opt-in NIP-29 and NIP-28 rooms into [`UnifiedChatRow`]s.
///
/// Honors `prefs.enabled_chat_feeds` and `prefs.nip29_inbox_mode` (`Inline` vs.
/// `GroupedByRelay`). Returns an empty `Vec` whenever neither feed is enabled.
pub fn build_spaces_rows(prefs: &dms::DmPrefsData) -> Vec<UnifiedChatRow> {
    let nip29_on = prefs.enabled_chat_feeds.contains(&ChatFeedType::Nip29);
    let nip28_on = prefs.enabled_chat_feeds.contains(&ChatFeedType::Nip28);
    if !nip29_on && !nip28_on {
        return Vec::new();
    }
    let groups = if nip29_on {
        SPACES_INBOX_GROUPS.peek().clone()
    } else {
        Vec::new()
    };
    let channels = if nip28_on {
        SPACES_INBOX_CHANNELS.peek().clone()
    } else {
        Vec::new()
    };
    project_spaces_rows_pure(&groups, &channels, prefs)
}

fn notification_mode_from_prefs(
    prefs: &dms::DmPrefsData,
    room_key: &str,
) -> nostrblue_protocol::messaging_types::ChatNotificationMode {
    if let Some((_, mode)) = prefs
        .room_notification_modes
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(room_key))
    {
        return *mode;
    }
    if prefs
        .muted_rooms
        .iter()
        .any(|k| k.eq_ignore_ascii_case(room_key))
    {
        return nostrblue_protocol::messaging_types::ChatNotificationMode::Muted;
    }
    nostrblue_protocol::messaging_types::ChatNotificationMode::All
}

fn project_spaces_rows_pure(
    groups: &[Nip29InboxGroup],
    channels: &[Nip28InboxChannel],
    prefs: &dms::DmPrefsData,
) -> Vec<UnifiedChatRow> {
    let now = crate::platform::timestamp::now_secs();
    let mut rows = Vec::new();

    if prefs.enabled_chat_feeds.contains(&ChatFeedType::Nip29) {
        match prefs.nip29_inbox_mode {
            Nip29InboxMode::Inline => {
                for g in groups {
                    let room_key = nip29_room_key(&g.relay_url, &g.group_id);
                    let is_pinned = prefs
                        .pinned_rooms
                        .iter()
                        .any(|k| k.eq_ignore_ascii_case(&room_key));
                    let is_archived = prefs
                        .archived_rooms
                        .iter()
                        .any(|k| k.eq_ignore_ascii_case(&room_key));
                    let notification_mode = notification_mode_from_prefs(prefs, &room_key);
                    let bucket = if is_archived {
                        UnifiedChatBucket::Archived
                    } else {
                        UnifiedChatBucket::Known
                    };
                    let enc_relay = encode_relay_url(&g.relay_url);
                    rows.push(UnifiedChatRow {
                        id: UnifiedChatId::Nip29 {
                            relay: g.relay_url.clone(),
                            group_id: g.group_id.clone(),
                        },
                        room_key,
                        protocol: ChatFeedType::Nip29,
                        bucket,
                        title: g.name.clone(),
                        preview: g.last_preview.clone(),
                        preview_sender_pubkey: g.last_sender_pubkey.clone(),
                        avatar: g
                            .picture
                            .as_deref()
                            .map(str::trim)
                            .filter(|url| crate::utils::validation::is_public_media_url(url))
                            .map(|url| UnifiedChatAvatar::ImageUrl(url.to_string()))
                            .unwrap_or_else(|| UnifiedChatAvatar::RelayIcon(relay_host_label(&g.relay_url))),
                        last_activity_ts: crate::stores::social::unified_messages::clamp_inbox_activity_ts(
                            g.last_activity_ts,
                            now,
                        ),
                        unread_count: g.unread_count,
                        unread_mention_count: 0,
                        notification_mode,
                        is_pinned,
                        is_archived,
                        is_pending_invite: false,
                        is_post_quantum: false,
                        has_draft: false,
                        has_pending_sends: false,
                        target_route: route_paths::group_detail(&enc_relay, &g.group_id, None),
                    });
                }
            }
            Nip29InboxMode::GroupedByRelay => {
                let mut by_relay: BTreeMap<String, Vec<&Nip29InboxGroup>> = BTreeMap::new();
                for g in groups {
                    by_relay
                        .entry(normalize_relay_url(&g.relay_url))
                        .or_default()
                        .push(g);
                }
                for (relay_url, items) in by_relay {
                    let room_key = format!("nip29-relay:{relay_url}");
                    let is_pinned = prefs
                        .pinned_rooms
                        .iter()
                        .any(|k| k.eq_ignore_ascii_case(&room_key));
                    let is_archived = prefs
                        .archived_rooms
                        .iter()
                        .any(|k| k.eq_ignore_ascii_case(&room_key));
                    let notification_mode = notification_mode_from_prefs(prefs, &room_key);
                    let bucket = if is_archived {
                        UnifiedChatBucket::Archived
                    } else {
                        UnifiedChatBucket::Known
                    };
                    let host = relay_host_label(&relay_url);
                    let newest = items.iter().max_by_key(|g| {
                        crate::stores::social::unified_messages::clamp_inbox_activity_ts(
                            g.last_activity_ts,
                            now,
                        )
                    });
                    let last_activity_ts = newest
                        .map(|g| {
                            crate::stores::social::unified_messages::clamp_inbox_activity_ts(
                                g.last_activity_ts,
                                now,
                            )
                        })
                        .unwrap_or(0);
                    let unread_total: u32 = items
                        .iter()
                        .fold(0u32, |acc, g| acc.saturating_add(g.unread_count));
                    let preview = match newest {
                        Some(g) => format!("{} group(s) · {}", items.len(), g.name),
                        None => format!("{} group(s)", items.len()),
                    };
                    rows.push(UnifiedChatRow {
                        id: UnifiedChatId::Nip29Relay {
                            relay: relay_url.clone(),
                        },
                        room_key,
                        protocol: ChatFeedType::Nip29,
                        bucket,
                        title: host.clone(),
                        preview,
                        preview_sender_pubkey: None,
                        avatar: UnifiedChatAvatar::RelayIcon(host),
                        last_activity_ts,
                        unread_count: unread_total,
                        unread_mention_count: 0,
                        notification_mode,
                        is_pinned,
                        is_archived,
                        is_pending_invite: false,
                        is_post_quantum: false,
                        has_draft: false,
                        has_pending_sends: false,
                        target_route: route_paths::groups(),
                    });
                }
            }
        }
    }

    if prefs.enabled_chat_feeds.contains(&ChatFeedType::Nip28) {
        for ch in channels {
            let room_key = nip28_room_key(&ch.channel_id);
            let is_pinned = prefs
                .pinned_rooms
                .iter()
                .any(|k| k.eq_ignore_ascii_case(&room_key));
            let is_archived = prefs
                .archived_rooms
                .iter()
                .any(|k| k.eq_ignore_ascii_case(&room_key));
            let notification_mode = notification_mode_from_prefs(prefs, &room_key);
            let bucket = if is_archived {
                UnifiedChatBucket::Archived
            } else {
                UnifiedChatBucket::Known
            };
            rows.push(UnifiedChatRow {
                id: UnifiedChatId::Nip28(ch.channel_id.clone()),
                room_key,
                protocol: ChatFeedType::Nip28,
                bucket,
                title: ch.name.clone(),
                preview: ch.last_preview.clone(),
                preview_sender_pubkey: ch.last_sender_pubkey.clone(),
                avatar: ch
                    .picture
                    .as_deref()
                    .map(str::trim)
                    .filter(|url| crate::utils::validation::is_public_media_url(url))
                    .map(|url| UnifiedChatAvatar::ImageUrl(url.to_string()))
                    .unwrap_or_else(|| UnifiedChatAvatar::MultiUser(Vec::new())),
                last_activity_ts: crate::stores::social::unified_messages::clamp_inbox_activity_ts(
                    ch.last_activity_ts,
                    now,
                ),
                unread_count: ch.unread_count,
                unread_mention_count: 0,
                notification_mode,
                is_pinned,
                is_archived,
                is_pending_invite: false,
                is_post_quantum: false,
                has_draft: false,
                has_pending_sends: false,
                target_route: route_paths::chat_detail(&ch.channel_id),
            });
        }
    }

    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_groups() -> Vec<Nip29InboxGroup> {
        vec![
            Nip29InboxGroup {
                relay_url: "wss://groups.example.com".to_string(),
                group_id: "builders".to_string(),
                name: "Builders".to_string(),
                picture: None,
                last_activity_ts: 200,
                last_preview: "Ship it!".to_string(),
                last_sender_pubkey: None,
                unread_count: 2,
            },
            Nip29InboxGroup {
                relay_url: "wss://groups.example.com".to_string(),
                group_id: "design".to_string(),
                name: "Design".to_string(),
                picture: None,
                last_activity_ts: 150,
                last_preview: "Looks crisp".to_string(),
                last_sender_pubkey: None,
                unread_count: 1,
            },
        ]
    }

    fn sample_channels() -> Vec<Nip28InboxChannel> {
        vec![Nip28InboxChannel {
            channel_id: "ab".repeat(32),
            name: "Nostr Dev".to_string(),
            picture: None,
            last_activity_ts: 180,
            last_preview: "Welcome!".to_string(),
            last_sender_pubkey: None,
            unread_count: 4,
        }]
    }

    #[test]
    fn disabled_feeds_emit_zero_rows() {
        let prefs = dms::DmPrefsData::default();
        let rows = project_spaces_rows_pure(&sample_groups(), &sample_channels(), &prefs);
        assert!(rows.is_empty());
    }

    #[test]
    fn nip29_inline_vs_grouped_by_relay_projection() {
        let mut prefs = dms::DmPrefsData::default();
        prefs.enabled_chat_feeds.push(ChatFeedType::Nip29);
        prefs.enabled_chat_feeds.push(ChatFeedType::Nip28);
        prefs.nip29_inbox_mode = Nip29InboxMode::Inline;

        let inline = project_spaces_rows_pure(&sample_groups(), &sample_channels(), &prefs);
        assert_eq!(inline.len(), 3);
        assert!(inline.iter().any(|r| matches!(&r.id, UnifiedChatId::Nip29 { group_id, .. } if group_id == "builders")));
        assert!(inline.iter().any(|r| matches!(&r.id, UnifiedChatId::Nip28(_))));

        prefs.nip29_inbox_mode = Nip29InboxMode::GroupedByRelay;
        let grouped = project_spaces_rows_pure(&sample_groups(), &sample_channels(), &prefs);
        assert_eq!(grouped.len(), 2);
        let folder = grouped
            .iter()
            .find(|r| matches!(&r.id, UnifiedChatId::Nip29Relay { .. }))
            .expect("relay folder row");
        assert_eq!(folder.title, "groups.example.com");
        assert_eq!(folder.unread_count, 3);
        assert_eq!(folder.last_activity_ts, 200);
    }

    #[test]
    fn spaces_picture_urls_reject_ssrf_and_non_https() {
        let (_, safe_pic) = parse_nip28_json_meta(
            r#"{"name":"Safe","picture":"https://cdn.example.com/ch.webp"}"#,
        );
        assert_eq!(
            safe_pic.as_deref(),
            Some("https://cdn.example.com/ch.webp")
        );

        for bad in [
            "http://cdn.example.com/ch.png",
            "https://127.0.0.1/ch.png",
            "https://localhost/ch.png",
            "https://[::ffff:10.0.0.1]/ch.png",
            "https://169.254.169.254/latest/meta-data",
            "https://user:pass@cdn.example.com/ch.png",
            "javascript:alert(1)",
            "data:image/png;base64,AA==",
        ] {
            let json = serde_json::json!({ "name": "Bad", "picture": bad }).to_string();
            let (_, parsed_pic) = parse_nip28_json_meta(&json);
            assert_eq!(parsed_pic, None, "unsafe picture {bad} must be rejected");
        }

        let mut prefs = dms::DmPrefsData::default();
        prefs.enabled_chat_feeds.push(ChatFeedType::Nip29);
        prefs.enabled_chat_feeds.push(ChatFeedType::Nip28);
        prefs.nip29_inbox_mode = Nip29InboxMode::Inline;

        let mut groups = sample_groups();
        groups[0].picture = Some("https://cdn.example.com/g.png".to_string());
        groups[1].picture = Some("https://[::ffff:127.0.0.1]/ssrf.png".to_string());

        let mut channels = sample_channels();
        channels[0].picture = Some("http://10.0.0.1/lan.png".to_string());

        let rows = project_spaces_rows_pure(&groups, &channels, &prefs);
        let safe_group = rows
            .iter()
            .find(|r| matches!(&r.id, UnifiedChatId::Nip29 { group_id, .. } if group_id == "builders"))
            .expect("safe group row");
        assert_eq!(
            safe_group.avatar,
            UnifiedChatAvatar::ImageUrl("https://cdn.example.com/g.png".to_string())
        );

        let unsafe_group = rows
            .iter()
            .find(|r| matches!(&r.id, UnifiedChatId::Nip29 { group_id, .. } if group_id == "design"))
            .expect("unsafe group row");
        assert!(matches!(unsafe_group.avatar, UnifiedChatAvatar::RelayIcon(_)));

        let unsafe_channel = rows
            .iter()
            .find(|r| matches!(&r.id, UnifiedChatId::Nip28(_)))
            .expect("unsafe channel row");
        assert!(!matches!(
            unsafe_channel.avatar,
            UnifiedChatAvatar::ImageUrl(_)
        ));
    }
}
