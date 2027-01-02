//! Mute/block/report (kind 10000, 1984)
//!
//! Functions for muting posts, blocking users, and reporting content (NIP-51, NIP-56).
use super::fetching::{fetch_events_aggregated, get_client};
use super::signals::HAS_SIGNER;
use crate::stores::replaceable_publish::{
    ListMutation, publish_verified_private_list_mutation,
};
use dioxus::prelude::ReadableExt;
use nostr_sdk::prelude::*;
use std::collections::HashSet;
use std::sync::OnceLock;
use std::time::Duration;

static BLOSSOM_SERVERS_PROVIDER: OnceLock<fn() -> Vec<String>> = OnceLock::new();

/// Register the callback that returns the active Blossom servers for BUD-09
/// blob reports without coupling `nostr_client` upward to `blossom_store`.
pub fn set_blossom_servers_provider(provider: fn() -> Vec<String>) {
    let _ = BLOSSOM_SERVERS_PROVIDER.set(provider);
}
/// Fetch the mute list (kind 10000) from relays
/// NIP-51: https://github.com/nostr-protocol/nips/blob/master/51.md
///
/// # Arguments
/// * `fresh` - If true, bypasses DB cache and fetches directly from relays.
///   Use `fresh=true` for mutations (mute/unmute/block/unblock) to avoid
///   publishing stale state that could overwrite changes from other devices.
///   Use `fresh=false` for read-only operations where cache is acceptable.
async fn fetch_mute_list(fresh: bool) -> std::result::Result<Option<nostr::event::Event>, String> {
    let current_pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not logged in")?;
    let pubkey_hex = crate::utils::nips::nip19::normalize_pubkey(&current_pubkey)?;
    let pubkey =
        nostr::key::PublicKey::from_hex(&pubkey_hex).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let filter = nostr::filter::Filter::new()
        .author(pubkey)
        .kind(nostr::event::Kind::from(10000));
    let select_newest = |events: Vec<nostr::event::Event>| {
        events
            .into_iter()
            .max_by(|a, b| match a.created_at.cmp(&b.created_at) {
                std::cmp::Ordering::Equal => b.id.cmp(&a.id),
                other => other,
            })
    };
    let mut all_events = Vec::new();
    let pool_res = if fresh {
        let client = get_client().ok_or("Client not initialized")?;
        super::fetching::ensure_relays_ready(&client).await;
        super::facade::fetch_with_client(
            &client,
            super::facade::FetchTarget::Auto(vec![filter.clone()]),
            super::facade::FetchProfile::Std,
        )
        .await
        .map_err(|e| e.to_string())
    } else {
        fetch_events_aggregated(filter.clone(), Duration::from_secs(10)).await
    };
    if let Ok(events) = &pool_res {
        all_events.extend(events.iter().cloned());
    }
    // Also check configured kind-10013 Private Outbox relays so a mute list
    // written strictly to Private Outbox via `lists_store` is symmetrically
    // readable here (resolving the 10000 / 10013 split-brain).
    let outbox = crate::stores::relay::nip65::OUTBOX_RELAYS.peek().clone();
    let mut outbox_ok = false;
    if !outbox.is_empty()
        && let Some(client) = get_client()
    {
        let connected: Vec<String> =
            crate::stores::relay::coverage::ensure_gossip_relays_connected(&client, &outbox)
                .await
                .into_iter()
                .map(|u| u.to_string())
                .collect();
        if !connected.is_empty()
            && let Ok(events) = crate::stores::relay::connection::fetch_events_from_relays(
                &client,
                filter,
                connected,
                Duration::from_secs(6),
            )
            .await
        {
            outbox_ok = true;
            all_events.extend(events);
        }
    }
    if let Err(e) = pool_res
        && !outbox_ok
    {
        log::error!("Failed to fetch mute list: {}", e);
        return Err(format!("Failed to fetch mute list: {}", e));
    }
    Ok(select_newest(all_events))
}
/// Get all muted event IDs (both public and NIP-44/NIP-04 private entries)
pub async fn get_muted_posts() -> std::result::Result<Vec<String>, String> {
    Ok(get_mute_list_data().await?.muted_posts.into_iter().collect())
}
/// Get muted posts, blocked users and muted words in a single fetch.
///
/// NIP-51 lets part or all of a mute list live in the event's `content` as
/// tags encrypted to the user. Those are decrypted and honored too — a
/// private mute used to be invisible here, so content muted by another of
/// the user's clients was still shown.
#[derive(Clone, Debug, Default)]
pub struct MuteListData {
    pub muted_posts: HashSet<String>,
    pub blocked_users: HashSet<String>,
    pub muted_words: HashSet<String>,
    /// NIP-51 `t` tags (muted hashtags), kept distinct from plain-text `word` tags
    /// so muting `#topic` does not hide prose containing the plain word `topic`.
    pub muted_hashtags: HashSet<String>,
}

/// Fold one mute-list tag into `data`.
fn absorb_tag(data: &mut MuteListData, tag: &nostr::event::Tag) {
    match tag.kind() {
        "e" => {
            if let Some(id) = tag.content().and_then(|id| nostr::event::EventId::parse(id).ok()) {
                data.muted_posts.insert(id.to_hex());
            }
        }
        "p" => {
            if let Some(pk) = tag.content().and_then(|pk| nostr::key::PublicKey::parse(pk).ok()) {
                data.blocked_users.insert(pk.to_hex());
            }
        }
        "word" => {
            if let Some(word) = tag.content() {
                let trimmed = word.trim();
                if !trimmed.is_empty() {
                    data.muted_words.insert(trimmed.to_string());
                }
            }
        }
        "t" => {
            if let Some(hashtag) = tag.content() {
                let normalized = hashtag.trim().trim_start_matches('#');
                if !normalized.is_empty() {
                    data.muted_hashtags.insert(normalized.to_string());
                }
            }
        }
        _ => {}
    }
}

pub async fn get_mute_list_data() -> std::result::Result<MuteListData, String> {
    match fetch_mute_list(false).await {
        Ok(Some(event)) => {
            let mut data = MuteListData::default();
            for tag in event.tags.iter() {
                absorb_tag(&mut data, tag);
            }
            let private_count = if !event.content.trim().is_empty() {
                match crate::utils::list_encryption::decrypt_private_tags(&event).await {
                    Ok(private) => {
                        let count = private.len();
                        for tag in &private {
                            absorb_tag(&mut data, tag);
                        }
                        Some(count)
                    }
                    Err(e) => {
                        let requires_signer = dioxus::core::Runtime::try_current()
                            .is_some()
                            && crate::stores::auth_store::AUTH_STATE
                                .peek()
                                .login_method
                                .as_ref()
                                .is_some_and(crate::stores::auth_store::LoginMethod::requires_signer);
                        if requires_signer {
                            return Err(format!(
                                "Failed to decrypt private mute list entries: {e}"
                            ));
                        }
                        log::debug!("Mute list content is not a readable private list: {e}");
                        None
                    }
                }
            } else {
                Some(0)
            };
            crate::stores::list_backup_guard::observe_inbound_event(&event, private_count);
            Ok(data)
        }
        Ok(None) => Ok(MuteListData::default()),
        Err(e) => {
            log::warn!("Failed to fetch mute list: {}", e);
            Err(e)
        }
    }
}
/// Normalize event ID to hex format (handles hex, note1, nevent1, and NIP-21 URIs)
fn normalize_event_id(event_id: &str) -> Result<String, String> {
    use nostr::nips::nip19::Nip19;
    if let Ok(id) = nostr::event::EventId::from_nostr_uri(event_id) {
        return Ok(id.to_hex());
    }
    if let Ok(id) = nostr::event::EventId::parse(event_id) {
        return Ok(id.to_hex());
    }
    let stripped = event_id.strip_prefix("nostr:").unwrap_or(event_id);
    if let Ok(Nip19::Event(nip19_event)) = Nip19::from_bech32(stripped) {
        return Ok(nip19_event.event_id.to_hex());
    }
    Err(format!("Invalid event ID: {}", event_id))
}
/// Check if a post is muted using cached data (synchronous, O(1))
pub fn is_post_muted_cached(event_id: &str, muted_posts: &HashSet<String>) -> Result<bool, String> {
    let normalized = normalize_event_id(event_id)?;
    Ok(muted_posts.contains(&normalized))
}
/// Check if a post is muted (async fallback, fetches from relays)
pub async fn is_post_muted(event_id: String) -> std::result::Result<bool, String> {
    let normalized = normalize_event_id(&event_id)?;
    let muted_posts = get_muted_posts().await?;
    Ok(muted_posts.contains(&normalized))
}
/// The user's mute list kind (NIP-51).
const MUTE_LIST_KIND: nostr::event::Kind = nostr::event::Kind::MuteList;

/// Apply one change to the user's mute list through the private-by-default
/// verified-publish helper: additions are NIP-44 encrypted into `content`,
/// removals strip matching entries from both public `tags` and private
/// `content`, and unknown public/private tags are kept verbatim.
async fn mutate_mute_list(mutation: ListMutation) -> std::result::Result<(), String> {
    publish_verified_private_list_mutation(
        MUTE_LIST_KIND,
        None,
        mutation,
        crate::stores::publish_queue::types::QueueEventType::Mute,
    )
    .await
    .map(|_| ())
    .map_err(|e| e.to_string())?;
    super::signals::invalidate_mute_block_cache();
    Ok(())
}

fn tag_names_event(tag: &nostr::event::Tag, target: &nostr::event::EventId) -> bool {
    tag.kind() == "e"
        && tag
            .content()
            .and_then(|id| nostr::event::EventId::parse(id).ok())
            .is_some_and(|id| id == *target)
}

fn tag_names_pubkey(tag: &nostr::event::Tag, target: &nostr::key::PublicKey) -> bool {
    tag.kind() == "p"
        && tag
            .content()
            .and_then(|pk| nostr::key::PublicKey::parse(pk).ok())
            .is_some_and(|pk| pk == *target)
}

fn tag_names_word(tag: &nostr::event::Tag, word: &str) -> bool {
    let target = word.trim();
    if target.is_empty() {
        return false;
    }
    tag.kind() == "word"
        && tag
            .content()
            .is_some_and(|w| w.trim().eq_ignore_ascii_case(target))
}

/// Mute a post (add to mute list kind 10000 as a private NIP-44 entry)
/// NIP-51: https://github.com/nostr-protocol/nips/blob/master/51.md
pub async fn mute_post(event_id: String) -> std::result::Result<(), String> {
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    log::info!("Muting post: {}", event_id);
    let target_event_id =
        nostr::event::EventId::parse(&event_id).map_err(|e| format!("Invalid event ID: {}", e))?;
    mutate_mute_list(ListMutation::add_tag_unless(
        nostr::event::Tag::event(target_event_id),
        move |tag| tag_names_event(tag, &target_event_id),
    ))
    .await
}
/// Unmute a post (remove from both public and private entries of mute list)
pub async fn unmute_post(event_id: String) -> std::result::Result<(), String> {
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    log::info!("Unmuting post: {}", event_id);
    let target_event_id =
        nostr::event::EventId::parse(&event_id).map_err(|e| format!("Invalid event ID: {}", e))?;
    // Nothing is published when the post is not in the list.
    mutate_mute_list(ListMutation::remove_where(move |tag| tag_names_event(tag, &target_event_id)))
        .await
}
/// Get all blocked user pubkeys (both public and NIP-44/NIP-04 private entries)
pub async fn get_blocked_users() -> std::result::Result<Vec<String>, String> {
    Ok(get_mute_list_data().await?.blocked_users.into_iter().collect())
}
/// Check if a user is blocked using cached data (synchronous, O(1))
pub fn is_user_blocked_cached(
    pubkey: &str,
    blocked_users: &HashSet<String>,
) -> Result<bool, String> {
    let normalized_pubkey = crate::utils::nips::nip19::normalize_pubkey(pubkey)?;
    Ok(blocked_users.contains(&normalized_pubkey))
}
/// Check if a user is blocked (async fallback, fetches from relays)
pub async fn is_user_blocked(pubkey: String) -> std::result::Result<bool, String> {
    let normalized_pubkey = crate::utils::nips::nip19::normalize_pubkey(&pubkey)?;
    let blocked_users = get_blocked_users().await?;
    Ok(blocked_users.contains(&normalized_pubkey))
}
/// Block a user (adds to mute list kind 10000 as a private NIP-44 entry)
pub async fn block_user(pubkey: String) -> std::result::Result<(), String> {
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    let normalized_pubkey = crate::utils::nips::nip19::normalize_pubkey(&pubkey)?;
    log::info!("Blocking user: {}", normalized_pubkey);
    let target_pubkey = nostr::key::PublicKey::from_hex(&normalized_pubkey)
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    mutate_mute_list(ListMutation::add_tag_unless(
        nostr::event::Tag::public_key(target_pubkey),
        move |tag| tag_names_pubkey(tag, &target_pubkey),
    ))
    .await
}
/// Unblock a user (remove from both public and private entries of mute list)
pub async fn unblock_user(pubkey: String) -> std::result::Result<(), String> {
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    let normalized_pubkey = crate::utils::nips::nip19::normalize_pubkey(&pubkey)?;
    log::info!("Unblocking user: {}", normalized_pubkey);
    let target_pubkey = nostr::key::PublicKey::from_hex(&normalized_pubkey)
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    mutate_mute_list(ListMutation::remove_where(move |tag| tag_names_pubkey(tag, &target_pubkey)))
        .await
}
pub async fn get_muted_words() -> std::result::Result<Vec<String>, String> {
    Ok(get_mute_list_data().await?.muted_words.into_iter().collect())
}


/// Mute a word or phrase (NIP-51 `word` tag, stored privately via NIP-44)
pub async fn mute_word(word: String) -> std::result::Result<(), String> {
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    let word = word.trim().to_string();
    if word.is_empty() {
        return Err("Word cannot be empty".to_string());
    }
    log::info!("Muting word: {}", word);
    let check_word = word.clone();
    mutate_mute_list(ListMutation::add_tag_unless(
        nostr::event::Tag::custom("word", vec![word]),
        move |tag| tag_names_word(tag, &check_word),
    ))
    .await
}

/// Unmute a word or phrase
pub async fn unmute_word(word: String) -> std::result::Result<(), String> {
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    let word = word.trim().to_string();
    if word.is_empty() {
        return Err("Word cannot be empty".to_string());
    }
    log::info!("Unmuting word: {}", word);
    mutate_mute_list(ListMutation::remove_where(move |tag| tag_names_word(tag, &word))).await
}

/// NIP-56 report types
/// See: https://github.com/nostr-protocol/nips/blob/master/56.md
const NIP56_REPORT_TYPES: &[&str] = &[
    "nudity",
    "malware",
    "profanity",
    "illegal",
    "spam",
    "impersonation",
    "other",
];
/// Report a post (publish kind 1984 event)
/// NIP-56: https://github.com/nostr-protocol/nips/blob/master/56.md
///
/// When `blob_hashes` is non-empty (BUD-09), the report also carries `x`
/// tags for the referenced Blossom blobs and is additionally `PUT` to the
/// `/report` endpoint of every configured Blossom server.
#[cfg_attr(not(feature = "code_hosting"), allow(dead_code))]
pub async fn report_post(
    event_id: String,
    author_pubkey: String,
    report_type: String,
    details: Option<String>,
    blob_hashes: Vec<String>,
) -> std::result::Result<String, String> {
    report_post_with_extra_tags(
        event_id,
        author_pubkey,
        report_type,
        details,
        blob_hashes,
        Vec::new(),
    )
    .await
}

/// Report a post with optional extra Nostr tags (e.g. `["a", community_a_tag]`
/// for NIP-72 community-scoped reports).
pub async fn report_post_with_extra_tags(
    event_id: String,
    author_pubkey: String,
    report_type: String,
    details: Option<String>,
    blob_hashes: Vec<String>,
    extra_tags: Vec<nostr::event::Tag>,
) -> std::result::Result<String, String> {
    let client = get_client().ok_or("Client not initialized")?;
    super::fetching::ensure_relays_ready(&client).await;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    let report_type = report_type.trim().to_lowercase();
    if report_type.is_empty() {
        return Err("Report type cannot be empty (NIP-56)".to_string());
    }
    if !NIP56_REPORT_TYPES.contains(&report_type.as_str()) {
        log::warn!(
            "Unknown NIP-56 report type '{}', proceeding (may be a future type)",
            report_type
        );
    }
    log::info!("Reporting post: {} for: {}", event_id, report_type);
    use nostr::nips::nip56::Report;
    use nostr::event::{EventId, Tag};
    use nostr::key::{PublicKey};
    use std::str::FromStr;
    let target_event_id =
        EventId::parse(&event_id).map_err(|e| format!("Invalid event ID: {}", e))?;
    let target_pubkey =
        PublicKey::parse(&author_pubkey).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let report = Report::from_str(&report_type).unwrap_or(Report::Other);
    // Per NIP-56, note/event reports carry an unmarked `p` tag identifying the
    // reported note's author alongside the marked `e` tag. Marking `p` with the
    // report type misattributes a post report as a profile-level report.
    let tags = vec![
        Tag::public_key(target_pubkey),
        Tag::from(nostr::nips::nip56::Nip56Tag::Event {
            id: target_event_id,
            report,
        }),
    ];
    // BUD-09: `["x", <sha256>, <nip-56 type>]` per reported blob, so relays
    // and Blossom servers both understand the same event.
    let mut tags = tags;
    for hash in &blob_hashes {
        if hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
            tags.push(Tag::custom("x", vec![hash.clone(), report_type.clone()]));
        }
    }
    tags.extend(extra_tags);
    let content = details.unwrap_or_default();
    let builder = nostr::event::EventBuilder::new(nostr::event::Kind::from(1984), content).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign report: {}", e))?;
    crate::stores::social::wot_store::ingest_live_report(&event);
    let event_id = event.id.to_hex();
    // BUD-09: fan the signed report out to every configured Blossom server.
    if !blob_hashes.is_empty() {
        let report_event = event.clone();
        // Snapshot the server list BEFORE spawning: `get_servers` reads a
        // GlobalSignal, and a detached task (`spawn_local` / `tokio::spawn`)
        // runs outside the Dioxus runtime — a GlobalSignal read there panics
        // ("Must be called from inside a Dioxus runtime"). The closure below
        // must only touch plain values.
        let servers = BLOSSOM_SERVERS_PROVIDER
            .get()
            .map(|f| f())
            .unwrap_or_default();
        crate::platform::spawn::spawn_detached(async move {
            for server in servers {
                let Ok(url) = nostr::types::Url::parse(&server) else {
                    continue;
                };
                let Ok(http) = crate::platform::http::http_client_cloned() else {
                    continue;
                };
                let client = nostr_blossom::client::BlossomClient::with_client(url, http);
                match client.report_blobs(&report_event).await {
                    Ok(()) => log::info!("BUD-09 report accepted by {server}"),
                    Err(e) => log::debug!("BUD-09 report to {server} failed: {e}"),
                }
            }
        });
    }
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("report".to_string()),
        None,
        std::collections::HashMap::new(),
    ).await;
    log::info!("Report queued: {}", event_id);
    Ok(event_id)
}

/// Report a user profile (publish NIP-56 kind 1984 event with marked `p` tag).
///
/// Immediately ingests the signed report into `wot_store` so the reporter sees
/// their own warning state without waiting for relay echo.
pub async fn report_user(
    target_pubkey: String,
    report_type: String,
    details: Option<String>,
) -> std::result::Result<String, String> {
    let client = get_client().ok_or("Client not initialized")?;
    super::fetching::ensure_relays_ready(&client).await;
    if !*HAS_SIGNER.read() {
        return Err("No signer attached. Cannot publish events.".to_string());
    }
    let report_type = report_type.trim().to_lowercase();
    if report_type.is_empty() {
        return Err("Report type cannot be empty (NIP-56)".to_string());
    }
    if !NIP56_REPORT_TYPES.contains(&report_type.as_str()) {
        log::warn!(
            "Unknown NIP-56 report type '{}', proceeding (may be a future type)",
            report_type
        );
    }
    let normalized = crate::utils::nips::nip19::normalize_pubkey(&target_pubkey)?;
    log::info!("Reporting user: {} for: {}", normalized, report_type);
    use nostr::event::{EventBuilder, Kind, Tag};
    use nostr::key::PublicKey;
    use nostr::nips::nip56::{Nip56Tag, Report};
    use std::str::FromStr;
    let pk = PublicKey::from_hex(&normalized).map_err(|e| format!("Invalid pubkey: {}", e))?;
    let report = Report::from_str(&report_type).unwrap_or(Report::Other);
    let tags = vec![Tag::from(Nip56Tag::PublicKey {
        public_key: pk,
        report,
    })];
    let content = details.unwrap_or_default();
    let builder = EventBuilder::new(Kind::from(1984), content).tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign user report: {}", e))?;
    let event_id = event.id.to_hex();
    crate::stores::social::wot_store::ingest_live_report(&event);
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("report".to_string()),
        None,
        std::collections::HashMap::new(),
    )
    .await;
    log::info!("User report queued: {}", event_id);
    Ok(event_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_names_word_only_matches_word_tags_without_stripping_hash() {
        let word_tag = nostr::event::Tag::custom("word", vec!["  Topic  ".to_string()]);
        let hash_word_tag = nostr::event::Tag::custom("word", vec!["#topic".to_string()]);
        let hashtag_tag = nostr::event::Tag::custom("t", vec!["topic".to_string()]);
        let hash_prefixed_hashtag = nostr::event::Tag::custom("t", vec!["#topic".to_string()]);

        assert!(tag_names_word(&word_tag, "topic"));
        assert!(tag_names_word(&word_tag, "  TOPIC "));
        assert!(!tag_names_word(&word_tag, ""));
        assert!(!tag_names_word(&word_tag, "   "));

        // Must never collide with muted hashtags (`t` tags) or strip `#` prefixes.
        assert!(!tag_names_word(&hashtag_tag, "topic"));
        assert!(!tag_names_word(&hashtag_tag, "#topic"));
        assert!(!tag_names_word(&hash_prefixed_hashtag, "topic"));
        assert!(!tag_names_word(&hash_word_tag, "topic"));
        assert!(tag_names_word(&hash_word_tag, "#topic"));
    }
}
