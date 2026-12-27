//! Scheduled-post queue persisted per-account locally AND backed up via
//! NIP-37 encrypted kind-31234 drafts (`draft_store::save_generic_draft`).
//!
//! A background loop in `LayoutBackgroundWatchers` wakes every 30 seconds
//! and publishes any scheduled post whose `publish_at_secs <= now_secs()`.

use nostrblue_protocol::CompactSortExt;
use crate::platform::{storage, timestamp};
use crate::stores::content::draft_store;
use crate::stores::nostr_client::publish_note_tracked;
use crate::stores::ui::notices::{self, UserNotice};
use crate::feeds::cache as feed_cache;
use crate::stores::auth_store;
use crate::utils::repost::FeedItem;
use dioxus::prelude::ReadableExt;
use serde::{Deserialize, Serialize};

const KIND_TEXT_NOTE: u16 = 1;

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
}

fn storage_key_for(pubkey_hex: &str) -> String {
    format!("nostr_blue_scheduled_posts_{pubkey_hex}")
}

fn draft_d_tag(id: &str) -> String {
    format!("scheduled-{id}")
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
    let item = ScheduledPost {
        id: id.clone(),
        content,
        tags,
        content_warning,
        is_protected,
        publish_at_secs,
        created_at: now,
    };
    let mut posts = list_scheduled_posts();
    posts.push(item.clone());
    save_scheduled_posts(&pk, &posts);

    // Best-effort encrypted NIP-37 draft backup (kind 31234, d = "scheduled-<id>").
    if let Ok(payload_json) = serde_json::to_string(&item) {
        let _ = draft_store::save_generic_draft(KIND_TEXT_NOTE, &draft_d_tag(&id), &payload_json)
            .await;
    }
    Ok(item)
}

/// Cancel a scheduled post locally and delete its NIP-37 encrypted draft.
pub async fn cancel_scheduled_post(id: &str) {
    let Some(pk) = auth_store::get_pubkey() else {
        return;
    };
    let mut posts = list_scheduled_posts();
    posts.retain(|p| p.id != id);
    save_scheduled_posts(&pk, &posts);
    let _ = draft_store::delete_generic_draft(KIND_TEXT_NOTE, &draft_d_tag(id)).await;
}

/// Re-entrancy guard preventing overlapping 30s ticker ticks from publishing
/// the same scheduled post twice while an external signer prompt is open.
static PUBLISH_DUE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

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
                // Immediately remove from storage after each successful publish so a crash
                // or interruption mid-batch cannot double-publish already-sent posts.
                let mut latest = storage::get::<Vec<ScheduledPost>>(&key).unwrap_or_default();
                latest.retain(|p| p.id != post.id);
                save_scheduled_posts(&pk, &latest);
                published_count += 1;
                if auth_store::session_current(session_gen) {
                    if let Some(ev) = result.event {
                        feed_cache::push_optimistic_feed_item(FeedItem::original(ev));
                    }
                    let _ = draft_store::delete_generic_draft(KIND_TEXT_NOTE, &draft_d_tag(&post.id))
                        .await;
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

    fn mk(id: &str, publish_at_secs: u64) -> ScheduledPost {
        ScheduledPost {
            id: id.to_string(),
            content: format!("post {id}"),
            tags: vec![],
            content_warning: None,
            is_protected: false,
            publish_at_secs,
            created_at: 1000,
        }
    }

    #[test]
    fn partition_due_posts_splits_and_orders_chronologically() {
        let posts = vec![mk("c", 5000), mk("a", 2000), mk("b", 1500), mk("d", 3000)];
        let (due, remaining) = partition_due_posts(posts, 2000);
        assert_eq!(due.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), vec!["b", "a"]);
        assert_eq!(
            remaining.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec!["d", "c"]
        );
    }
}
