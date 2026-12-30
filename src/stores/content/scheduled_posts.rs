//! Scheduled-post queue persisted per-account locally AND backed up via
//! NIP-37 encrypted kind-31234 drafts (`draft_store::save_generic_draft` /
//! `load_generic_drafts` / `delete_generic_draft`).
//!
//! A background loop in `LayoutBackgroundWatchers` hydrates NIP-37 drafts from
//! private relays (flushing any offline pending tombstones first so cancelled or
//! already-published posts can never resurrect) and wakes every 30 seconds to
//! publish any scheduled post whose `publish_at_secs <= now_secs()`.

use crate::feeds::cache as feed_cache;
use crate::platform::{storage, timestamp};
use crate::stores::auth_store;
use crate::stores::content::draft_store;
use crate::stores::nostr_client::publish_note_tracked;
use crate::stores::ui::notices::{self, UserNotice};
use crate::utils::repost::FeedItem;
use dioxus::prelude::*;
use nostrblue_protocol::CompactSortExt;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

const KIND_TEXT_NOTE: u16 = 1;

/// Monotonic revision bumped whenever the active account's scheduled-post queue
/// changes (local schedule/cancel, background publish, or NIP-37 relay hydration).
pub static SCHEDULED_POSTS_VERSION: GlobalSignal<u64> = Signal::global(|| 0);

pub fn reset_account_state() {
    if dioxus::core::Runtime::try_current().is_some() {
        *SCHEDULED_POSTS_VERSION.write() = 0;
    }
}

fn bump_version() {
    if dioxus::core::Runtime::try_current().is_some() {
        let next = SCHEDULED_POSTS_VERSION.peek().wrapping_add(1);
        *SCHEDULED_POSTS_VERSION.write() = next;
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledPost {
    pub id: String,
    pub content: String,
    pub tags: Vec<Vec<String>>,
    pub content_warning: Option<String>,
    pub is_protected: bool,
    /// Unix epoch seconds at or after which the post should be published.
    pub publish_at_secs: u64,
    pub created_at: u64,
    /// `true` once mirrored to relays via NIP-37 `save_generic_draft`.
    #[serde(default)]
    pub synced_to_relay: bool,
}

impl ScheduledPost {
    /// Serialize as a valid NIP-37 unsigned kind-1 Nostr event JSON payload
    /// (`{ kind, pubkey, created_at, content, tags }`) with `created_at` set to
    /// `publish_at_secs` and NIP-36 (`content-warning`) / NIP-70 (`-`) tags preserved.
    pub fn to_unsigned_event_json(&self, pubkey: &str) -> Result<String, String> {
        let mut tags = self.tags.clone();
        if let Some(ref cw) = self.content_warning
            && !tags
                .iter()
                .any(|t| t.first().is_some_and(|k| k == "content-warning"))
        {
            tags.push(vec!["content-warning".to_string(), cw.clone()]);
        }
        if self.is_protected && !tags.iter().any(|t| t.first().is_some_and(|k| k == "-")) {
            tags.push(vec!["-".to_string()]);
        }
        let unsigned = serde_json::json!({
            "kind": KIND_TEXT_NOTE,
            "pubkey": pubkey,
            "created_at": self.publish_at_secs,
            "content": self.content,
            "tags": tags,
        });
        serde_json::to_string(&unsigned)
            .map_err(|e| format!("Failed to serialize scheduled draft event: {e}"))
    }

    /// Parse a decrypted NIP-37 scheduled draft payload, supporting standard
    /// unsigned kind-1 Nostr event JSON as well as legacy internal-struct JSON
    /// so existing scheduled drafts are never lost.
    pub fn from_draft_payload(
        expected_id: &str,
        decrypted_json: &str,
        draft_event_created_at: u64,
    ) -> Result<Self, String> {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(decrypted_json)
            && value.get("kind").and_then(|v| v.as_u64()) == Some(u64::from(KIND_TEXT_NOTE))
            && let Some(content) = value.get("content").and_then(|v| v.as_str())
            && let Some(raw_tags) = value.get("tags").and_then(|v| v.as_array())
            && let Some(publish_at_secs) = value.get("created_at").and_then(|v| v.as_u64())
        {
            let mut tags: Vec<Vec<String>> = Vec::new();
            let mut content_warning: Option<String> = None;
            let mut is_protected = false;
            for tag_val in raw_tags {
                let Some(arr) = tag_val.as_array() else {
                    continue;
                };
                let str_tag: Vec<String> = arr
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
                if str_tag.is_empty() {
                    continue;
                }
                match str_tag[0].as_str() {
                    "content-warning" => {
                        content_warning = Some(str_tag.get(1).cloned().unwrap_or_default());
                    }
                    "-" if str_tag.len() == 1 => {
                        is_protected = true;
                    }
                    _ => tags.push(str_tag),
                }
            }
            return Ok(Self {
                id: expected_id.to_string(),
                content: content.to_string(),
                tags,
                content_warning,
                is_protected,
                publish_at_secs,
                created_at: draft_event_created_at,
                synced_to_relay: true,
            });
        }

        // Legacy fallback: previously encrypted raw `ScheduledPost` struct JSON.
        let mut legacy = serde_json::from_str::<ScheduledPost>(decrypted_json)
            .map_err(|e| format!("Failed to parse scheduled post draft: {e}"))?;
        if legacy.id != expected_id {
            return Err(format!(
                "Mismatched scheduled draft id: expected {expected_id}, got {}",
                legacy.id
            ));
        }
        legacy.synced_to_relay = true;
        Ok(legacy)
    }
}

fn storage_key_for(pubkey_hex: &str) -> String {
    format!("nostr_blue_scheduled_posts_{pubkey_hex}")
}

fn tombstones_key_for(pubkey_hex: &str) -> String {
    format!("nostr_blue_scheduled_tombstones_{pubkey_hex}")
}

fn draft_d_tag(id: &str) -> String {
    format!("scheduled-{id}")
}

fn load_pending_tombstones(pubkey_hex: &str) -> HashSet<String> {
    storage::get::<Vec<String>>(&tombstones_key_for(pubkey_hex))
        .unwrap_or_default()
        .into_iter()
        .collect()
}

fn save_pending_tombstones(pubkey_hex: &str, ids: &HashSet<String>) {
    let key = tombstones_key_for(pubkey_hex);
    if ids.is_empty() {
        let _ = storage::delete(&key);
    } else {
        let mut list: Vec<String> = ids.iter().cloned().collect();
        list.sort();
        let _ = storage::set(&key, &list);
    }
}

fn record_pending_tombstone(pubkey_hex: &str, id: &str) {
    let mut set = load_pending_tombstones(pubkey_hex);
    if set.insert(id.to_string()) {
        save_pending_tombstones(pubkey_hex, &set);
    }
}

fn clear_pending_tombstone(pubkey_hex: &str, id: &str) {
    let mut set = load_pending_tombstones(pubkey_hex);
    if set.remove(id) {
        save_pending_tombstones(pubkey_hex, &set);
    }
}

/// Pure reconciliation between local scheduled posts, decrypted remote NIP-37
/// drafts, and locally recorded offline pending tombstones:
/// - Remote posts not in `pending_tombstones` are kept (`synced_to_relay = true`).
/// - Local posts with `synced_to_relay == true` that disappeared from remote were
///   cancelled or published on another device and are removed locally.
/// - Local posts with `synced_to_relay == false` not in `pending_tombstones` are
///   preserved locally so offline-created schedules are never lost.
pub fn reconcile_scheduled_posts(
    local: Vec<ScheduledPost>,
    remote: Vec<ScheduledPost>,
    pending_tombstones: &HashSet<String>,
) -> Vec<ScheduledPost> {
    let mut merged: HashMap<String, ScheduledPost> = HashMap::new();
    for mut r in remote {
        if pending_tombstones.contains(&r.id) {
            continue;
        }
        r.synced_to_relay = true;
        merged.insert(r.id.clone(), r);
    }
    for l in local {
        if pending_tombstones.contains(&l.id) {
            continue;
        }
        if merged.contains_key(&l.id) {
            continue;
        }
        if !l.synced_to_relay {
            merged.insert(l.id.clone(), l);
        }
    }
    let mut out: Vec<ScheduledPost> = merged.into_values().collect();
    out.sort_compact_by_key(|p| (p.publish_at_secs, p.created_at));
    out
}

/// Pure partitioning helper: splits scheduled posts into `(due, remaining)`.
pub fn partition_due_posts(
    posts: Vec<ScheduledPost>,
    now_secs: u64,
) -> (Vec<ScheduledPost>, Vec<ScheduledPost>) {
    let mut due = Vec::new();
    let mut remaining = Vec::new();
    for post in posts {
        if post.publish_at_secs <= now_secs {
            due.push(post);
        } else {
            remaining.push(post);
        }
    }
    due.sort_compact_by_key(|p| p.publish_at_secs);
    remaining.sort_compact_by_key(|p| p.publish_at_secs);
    (due, remaining)
}

pub fn list_scheduled_posts() -> Vec<ScheduledPost> {
    let Some(pk) = auth_store::get_pubkey() else {
        return Vec::new();
    };
    let mut posts = storage::get::<Vec<ScheduledPost>>(&storage_key_for(&pk)).unwrap_or_default();
    posts.sort_compact_by_key(|p| p.publish_at_secs);
    posts
}

fn save_scheduled_posts(pubkey_hex: &str, posts: &[ScheduledPost]) {
    let _ = storage::set(&storage_key_for(pubkey_hex), posts);
    bump_version();
}

/// Schedule a note for future publishing and mirror it as an encrypted NIP-37 draft.
pub async fn schedule_post(
    content: String,
    tags: Vec<Vec<String>>,
    content_warning: Option<String>,
    is_protected: bool,
    publish_at_secs: u64,
) -> Result<ScheduledPost, String> {
    let pk = auth_store::get_pubkey().ok_or("Not authenticated")?;
    let now = timestamp::now_secs();
    if publish_at_secs <= now {
        return Err("Scheduled time must be in the future".to_string());
    }
    let id = uuid::Uuid::new_v4().to_string();
    let mut item = ScheduledPost {
        id: id.clone(),
        content,
        tags,
        content_warning,
        is_protected,
        publish_at_secs,
        created_at: now,
        synced_to_relay: false,
    };
    let mut posts = list_scheduled_posts();
    posts.push(item.clone());
    save_scheduled_posts(&pk, &posts);

    // Best-effort encrypted NIP-37 draft backup (kind 31234, unsigned kind-1 event JSON).
    if let Ok(payload_json) = item.to_unsigned_event_json(&pk)
        && draft_store::save_generic_draft(KIND_TEXT_NOTE, &draft_d_tag(&id), &payload_json)
            .await
            .is_ok()
    {
        item.synced_to_relay = true;
        let mut latest = storage::get::<Vec<ScheduledPost>>(&storage_key_for(&pk)).unwrap_or_default();
        if let Some(slot) = latest.iter_mut().find(|p| p.id == id) {
            slot.synced_to_relay = true;
            save_scheduled_posts(&pk, &latest);
        }
    }
    Ok(item)
}

/// Cancel a scheduled post locally, persist an offline tombstone guard, and
/// publish its NIP-37 empty-content tombstone to relays.
pub async fn cancel_scheduled_post(id: &str) {
    let Some(pk) = auth_store::get_pubkey() else {
        return;
    };
    record_pending_tombstone(&pk, id);
    let mut posts = list_scheduled_posts();
    posts.retain(|p| p.id != id);
    save_scheduled_posts(&pk, &posts);
    if draft_store::delete_generic_draft(KIND_TEXT_NOTE, &draft_d_tag(id))
        .await
        .is_ok()
    {
        clear_pending_tombstone(&pk, id);
    }
}

/// Re-entrancy guard preventing overlapping 30s ticker ticks from publishing
/// the same scheduled post twice while an external signer prompt is open.
static PUBLISH_DUE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Re-entrancy guard preventing overlapping NIP-37 hydration passes.
static HYDRATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Hydrate encrypted NIP-37 scheduled posts (`kind 31234`, `k = "1"`,
/// `d = "scheduled-<id>"`) from private relays, flushing any offline tombstones
/// and retrying unsynced local schedules first.
pub async fn hydrate_scheduled_posts_from_relays() -> Result<usize, String> {
    let Ok(_lock) = HYDRATE_LOCK.try_lock() else {
        return Ok(0);
    };
    if !auth_store::is_authenticated() || !*crate::stores::nostr_client::HAS_SIGNER.peek() {
        return Ok(0);
    }
    let session_gen = auth_store::session_generation();
    let Some(pk) = auth_store::get_pubkey() else {
        return Ok(0);
    };

    crate::stores::relay::wait_for_user_relays(
        Duration::from_secs(5),
        "scheduled_posts::hydrate_scheduled_posts_from_relays",
    )
    .await;
    if !auth_store::session_current(session_gen) {
        return Ok(0);
    }

    // 1. Flush any offline pending tombstones so cancelled/published posts
    //    never resurrect from relays.
    let pending_tombstones = load_pending_tombstones(&pk);
    if !pending_tombstones.is_empty() {
        let mut remaining_tombstones = pending_tombstones.clone();
        for id in &pending_tombstones {
            if !auth_store::session_current(session_gen) {
                return Ok(0);
            }
            if draft_store::delete_generic_draft(KIND_TEXT_NOTE, &draft_d_tag(id))
                .await
                .is_ok()
            {
                remaining_tombstones.remove(id);
            }
        }
        if auth_store::session_current(session_gen) {
            save_pending_tombstones(&pk, &remaining_tombstones);
        }
    }

    // 2. Retry NIP-37 upload for any locally queued post not yet synced to relays.
    let key = storage_key_for(&pk);
    let local_before = storage::get::<Vec<ScheduledPost>>(&key).unwrap_or_default();
    let unsynced: Vec<ScheduledPost> = local_before
        .iter()
        .filter(|p| !p.synced_to_relay)
        .cloned()
        .collect();
    if !unsynced.is_empty() {
        let mut newly_synced: HashSet<String> = HashSet::new();
        for post in unsynced {
            if !auth_store::session_current(session_gen) {
                return Ok(0);
            }
            if let Ok(payload) = post.to_unsigned_event_json(&pk)
                && draft_store::save_generic_draft(KIND_TEXT_NOTE, &draft_d_tag(&post.id), &payload)
                    .await
                    .is_ok()
            {
                newly_synced.insert(post.id);
            }
        }
        if !newly_synced.is_empty() && auth_store::session_current(session_gen) {
            let mut latest = storage::get::<Vec<ScheduledPost>>(&key).unwrap_or_default();
            for p in &mut latest {
                if newly_synced.contains(&p.id) {
                    p.synced_to_relay = true;
                }
            }
            save_scheduled_posts(&pk, &latest);
        }
    }

    // 3. Fetch & decrypt surviving NIP-37 drafts for kind 1.
    let drafts = draft_store::load_generic_drafts(KIND_TEXT_NOTE).await?;
    if !auth_store::session_current(session_gen)
        || auth_store::get_pubkey().as_deref() != Some(pk.as_str())
    {
        return Ok(0);
    }

    let current_tombstones = load_pending_tombstones(&pk);
    let mut remote_posts: Vec<ScheduledPost> = Vec::new();
    for (d_tag, decrypted_json, draft_created_at) in drafts {
        let Some(expected_id) = d_tag.strip_prefix("scheduled-") else {
            continue;
        };
        if current_tombstones.contains(expected_id) {
            continue;
        }
        match ScheduledPost::from_draft_payload(expected_id, &decrypted_json, draft_created_at) {
            Ok(post) => {
                remote_posts.push(post);
            }
            Err(e) => {
                log::warn!("Failed to parse scheduled post draft {d_tag}: {e}");
            }
        }
    }

    // 4. Reconcile against the latest local list (preserving any posts added
    //    while the relay fetch was in flight) and persist.
    let local_now = storage::get::<Vec<ScheduledPost>>(&key).unwrap_or_default();
    let reconciled = reconcile_scheduled_posts(local_now.clone(), remote_posts, &current_tombstones);
    let count = reconciled.len();
    if reconciled != local_now {
        save_scheduled_posts(&pk, &reconciled);
    }
    Ok(count)
}

/// Check for and publish any scheduled posts whose `publish_at_secs <= now`.
pub async fn publish_due_scheduled_posts() {
    let Ok(_lock) = PUBLISH_DUE_LOCK.try_lock() else {
        return;
    };
    if !auth_store::is_authenticated() || !*crate::stores::nostr_client::HAS_SIGNER.peek() {
        return;
    }
    let session_gen = auth_store::session_generation();
    let Some(pk) = auth_store::get_pubkey() else {
        return;
    };
    let all = list_scheduled_posts();
    if all.is_empty() {
        return;
    }
    let now = timestamp::now_secs();
    let (due, _initial_remaining) = partition_due_posts(all, now);
    if due.is_empty() {
        return;
    }

    let mut published_count = 0usize;
    let key = storage_key_for(&pk);
    for post in due {
        // Abort immediately if the user switched accounts or logged out while
        // a previous post was awaiting external signer approval.
        if !auth_store::session_current(session_gen)
            || auth_store::get_pubkey().as_deref() != Some(pk.as_str())
        {
            log::warn!("Scheduled post publish aborted: session changed mid-batch");
            break;
        }
        // Re-check local storage before publishing in case the user cancelled
        // this post while an earlier post was awaiting signer approval.
        let still_scheduled = storage::get::<Vec<ScheduledPost>>(&key)
            .unwrap_or_default()
            .iter()
            .any(|p| p.id == post.id);
        if !still_scheduled {
            log::info!("Skipping scheduled post {}: cancelled before publish", post.id);
            continue;
        }
        match publish_note_tracked(
            post.content.clone(),
            post.tags.clone(),
            post.content_warning.clone(),
            post.is_protected,
        )
        .await
        {
            Ok(result) => {
                // Record offline tombstone guard and remove from local queue BEFORE
                // awaiting relay deletion so a crash/disconnect cannot double-publish.
                record_pending_tombstone(&pk, &post.id);
                let mut latest = storage::get::<Vec<ScheduledPost>>(&key).unwrap_or_default();
                latest.retain(|p| p.id != post.id);
                save_scheduled_posts(&pk, &latest);
                published_count += 1;
                if auth_store::session_current(session_gen) {
                    if let Some(ev) = result.event {
                        feed_cache::push_optimistic_feed_item(FeedItem::original(ev));
                    }
                    if draft_store::delete_generic_draft(KIND_TEXT_NOTE, &draft_d_tag(&post.id))
                        .await
                        .is_ok()
                    {
                        clear_pending_tombstone(&pk, &post.id);
                    }
                }
            }
            Err(e) => {
                log::warn!("Scheduled post {} failed, keeping for retry: {e}", post.id);
            }
        }
    }
    if published_count > 0 && auth_store::session_current(session_gen) {
        notices::push_notice(UserNotice::ScheduledPublished {
            count: published_count,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(id: &str, publish_at_secs: u64, synced_to_relay: bool) -> ScheduledPost {
        ScheduledPost {
            id: id.to_string(),
            content: format!("post {id}"),
            tags: vec![],
            content_warning: None,
            is_protected: false,
            publish_at_secs,
            created_at: 1000,
            synced_to_relay,
        }
    }

    #[test]
    fn partition_due_posts_splits_and_orders_chronologically() {
        let posts = vec![
            mk("c", 5000, true),
            mk("a", 2000, true),
            mk("b", 1500, false),
            mk("d", 3000, true),
        ];
        let (due, remaining) = partition_due_posts(posts, 2000);
        assert_eq!(due.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), vec!["b", "a"]);
        assert_eq!(
            remaining.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec!["d", "c"]
        );
    }

    #[test]
    fn reconcile_handles_remote_add_tombstone_delete_offline_tombstone_and_unsynced_local() {
        let local = vec![
            mk("cancelled_on_other_device", 2000, true),
            mk("created_offline", 3000, false),
            mk("still_active", 4000, true),
        ];
        let remote = vec![
            mk("still_active", 4000, true),
            mk("from_other_device", 2500, true),
            mk("cancelled_offline_here", 1500, true),
        ];
        let mut tombstones = HashSet::new();
        tombstones.insert("cancelled_offline_here".to_string());

        let merged = reconcile_scheduled_posts(local, remote, &tombstones);
        let ids: Vec<&str> = merged.iter().map(|p| p.id.as_str()).collect();
        // Ordered chronologically: from_other_device (2500), created_offline (3000), still_active (4000).
        // `cancelled_on_other_device` was synced & missing remotely -> deleted locally.
        // `cancelled_offline_here` is in pending_tombstones -> NOT resurrected.
        assert_eq!(ids, vec!["from_other_device", "created_offline", "still_active"]);
        assert!(merged[0].synced_to_relay);
        assert!(!merged[1].synced_to_relay);
        assert!(merged[2].synced_to_relay);
    }

    #[test]
    fn scheduled_post_nip37_unsigned_event_roundtrip_and_legacy_fallback() {
        let original = ScheduledPost {
            id: "abc-123".to_string(),
            content: "Hello future Nostr!".to_string(),
            tags: vec![vec!["t".to_string(), "nostr".to_string()]],
            content_warning: Some("spoilers".to_string()),
            is_protected: true,
            publish_at_secs: 1_900_000_000,
            created_at: 1_800_000_000,
            synced_to_relay: false,
        };
        let unsigned_json = original
            .to_unsigned_event_json("0000000000000000000000000000000000000000000000000000000000000001")
            .unwrap();
        let val: serde_json::Value = serde_json::from_str(&unsigned_json).unwrap();
        assert_eq!(val["kind"], 1);
        assert_eq!(val["created_at"], 1_900_000_000);
        assert_eq!(val["content"], "Hello future Nostr!");

        let restored =
            ScheduledPost::from_draft_payload("abc-123", &unsigned_json, 1_800_000_000).unwrap();
        assert_eq!(restored.id, "abc-123");
        assert_eq!(restored.content, original.content);
        assert_eq!(restored.tags, original.tags);
        assert_eq!(restored.content_warning, original.content_warning);
        assert_eq!(restored.is_protected, original.is_protected);
        assert_eq!(restored.publish_at_secs, original.publish_at_secs);
        assert_eq!(restored.created_at, 1_800_000_000);
        assert!(restored.synced_to_relay);

        // Legacy raw struct JSON still deserializes cleanly.
        let legacy_json = serde_json::to_string(&original).unwrap();
        let legacy_restored =
            ScheduledPost::from_draft_payload("abc-123", &legacy_json, 1_800_000_000).unwrap();
        assert_eq!(legacy_restored.content, original.content);
        assert!(legacy_restored.synced_to_relay);
    }
}
