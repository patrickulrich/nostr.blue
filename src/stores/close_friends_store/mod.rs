//! Close Friends encrypted photos, stories, list management, and private
//! interaction store.
//!
//! Shares the app's existing live `Kind::GiftWrap` (`1059`) stream via demuxing
//! in `stores::social::dms::sync` — zero extra relay subscriptions and zero DM
//! conversation pollution.

use nostrblue_protocol::CompactSortExt;
pub mod delivery;
pub mod list;
pub mod media;

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};

use dioxus::prelude::*;
use nostr::event::{EventId, Kind};
use nostr::nips::nip59::UnwrappedGift;
use nostrblue_protocol::close_friends::{
    self, is_close_friends_engagement_for, is_close_friends_post_rumor,
    is_close_friends_story_rumor, is_private_media_comment_rumor_for,
    is_private_media_reaction_rumor_for, parse_encrypted_imeta_tag,
    private_interaction_target_id_for, EncryptedImeta,
};
use nostrblue_protocol::event::first_tag_value;
use nostrblue_protocol::nip68::PhotoPost;
use nostrblue_protocol::nip36;
use nostrblue_protocol::stories::{self, StoryText};

use crate::stores::auth_store;
use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::stores::nostr_client;
use crate::stores::social::content_policy;

const MAX_PRIVATE_POSTS: usize = 200;
const MAX_PRIVATE_STORIES: usize = 120;
const MAX_PRIVATE_INTERACTION_BUCKETS: usize = 200;
const MAX_REACTIONS_PER_TARGET: usize = 200;
const MAX_COMMENTS_PER_TARGET: usize = 200;
const MAX_FUTURE_STORY_SKEW_SECS: u64 = 300;

/// Sync status for the user's NIP-51 `d="close-friends"` list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CloseFriendsSyncState {
    #[default]
    Idle,
    Loading,
    Ready,
    Error(String),
}

/// One private reaction (`kind 7` rumor) on a Close Friends photo or story.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivateReaction {
    pub author: String,
    pub emoji: String,
    pub created_at: u64,
}

/// One private NIP-22 comment (`kind 1111` rumor) on a Close Friends photo or story.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivateComment {
    pub id: String,
    pub author: String,
    pub content: String,
    pub created_at: u64,
}

/// Aggregated private interactions for one Close Friends post rumor ID.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrivatePostInteractions {
    pub reactions: Vec<PrivateReaction>,
    pub comments: Vec<PrivateComment>,
}

/// Parsed unwrapped Close Friends story rumor (`kind 20` / `kind 22`).
#[derive(Clone, Debug, PartialEq)]
pub struct PrivateStoryRumor {
    pub id: String,
    pub author: String,
    pub created_at: u64,
    pub expires_at: u64,
    pub is_video: bool,
    pub caption: String,
    pub media: EncryptedImeta,
    pub overlays: Vec<StoryText>,
    pub content_warning: Option<Option<String>>,
    pub recipients: Vec<String>,
}

/// Signed-in user's Close Friends list (64-char lowercase hex pubkeys, capped at 60).
pub static CLOSE_FRIENDS_MEMBERS: GlobalSignal<Vec<String>> = Signal::global(Vec::new);

/// Sync status for the Close Friends list.
pub static CLOSE_FRIENDS_SYNC_STATE: GlobalSignal<CloseFriendsSyncState> =
    Signal::global(CloseFriendsSyncState::default);

/// Unwrapped Close Friends photo posts (`kind 20`), keyed by rumor ID hex.
pub static CLOSE_FRIENDS_POSTS: GlobalEntityStore<String, PhotoPost> =
    Global::new(|| EntityMap::new(MAX_PRIVATE_POSTS));

/// Unwrapped Close Friends stories (`kind 20`/`22`), keyed by rumor ID hex.
pub static CLOSE_FRIENDS_STORIES: GlobalEntityStore<String, PrivateStoryRumor> =
    Global::new(|| EntityMap::new(MAX_PRIVATE_STORIES));

/// Unwrapped private likes & comments keyed by target post rumor ID hex.
pub static CLOSE_FRIENDS_INTERACTIONS: GlobalEntityStore<String, PrivatePostInteractions> =
    Global::new(|| EntityMap::new(MAX_PRIVATE_INTERACTION_BUCKETS));

/// Monotonic revision counter bumped whenever private posts, stories, or
/// interactions mutate (cheap dependency for feed/story memos).
pub static CLOSE_FRIENDS_REVISION: GlobalSignal<u64> = Signal::global(|| 0);

/// Generation counter for debounced list publishes (incremented on mutation and logout).
pub(crate) static LIST_PUBLISH_GEN: AtomicU64 = AtomicU64::new(0);

fn bump_revision() {
    CLOSE_FRIENDS_REVISION.with_mut(|rev| *rev = rev.wrapping_add(1));
}

/// Admission filter for unsolicited gift-wrapped Close Friends posts:
/// accepts `me`, anyone in our Close Friends list, or anyone we follow;
/// rejects blocked authors unconditionally.
pub fn is_sender_admitted(sender_hex: &str) -> bool {
    if content_policy::is_author_blocked_cached(sender_hex) {
        return false;
    }
    let Some(our_hex) = auth_store::get_pubkey() else {
        return false;
    };
    if sender_hex.eq_ignore_ascii_case(&our_hex) {
        return true;
    }
    // Hydrate cached Close Friends members from local storage if memory is still empty
    // (early gift wraps can arrive right after login before the list sync finishes).
    if CLOSE_FRIENDS_MEMBERS.peek().is_empty() {
        list::hydrate_from_local_storage_sync(&our_hex);
    }
    if CLOSE_FRIENDS_MEMBERS
        .peek()
        .iter()
        .any(|m| m.eq_ignore_ascii_case(sender_hex))
    {
        return true;
    }
    nostr_client::is_following_cached(sender_hex)
}

/// Ingest an unwrapped NIP-59 Close Friends photo or story rumor from the
/// shared DM gift-wrap stream.
pub fn ingest_unwrapped_post(unwrapped: &UnwrappedGift) {
    if unwrapped.sender != unwrapped.rumor.pubkey {
        log::warn!("Dropping Close Friends rumor: seal sender != rumor pubkey");
        return;
    }
    if !is_close_friends_post_rumor(&unwrapped.rumor) {
        return;
    }
    let sender_hex = unwrapped.sender.to_hex();
    if !is_sender_admitted(&sender_hex) {
        log::debug!("Ignoring Close Friends post from non-admitted sender {sender_hex}");
        return;
    }

    if is_close_friends_story_rumor(&unwrapped.rumor) {
        ingest_private_story_rumor(&unwrapped.rumor, unwrapped.sender);
        return;
    }

    if let Some(post) = PhotoPost::parse_private(&unwrapped.rumor, unwrapped.sender) {
        let changed = CLOSE_FRIENDS_POSTS
            .resolve()
            .insert_entry(post.id.clone(), post);
        if changed {
            bump_revision();
        }
    }
}

/// Parse and insert a private Close Friends story rumor into `CLOSE_FRIENDS_STORIES`.
pub(crate) fn ingest_private_story_rumor(
    rumor: &nostr::event::UnsignedEvent,
    verified_sender: nostr::key::PublicKey,
) {
    if verified_sender != rumor.pubkey {
        return;
    }
    let kind = rumor.kind.as_u16();
    if !stories::is_story_tags(kind, &rumor.tags) {
        return;
    }
    let now = crate::platform::timestamp::now_secs();
    let clamped_created_at = rumor
        .created_at
        .as_secs()
        .min(now.saturating_add(MAX_FUTURE_STORY_SKEW_SECS));
    let max_expires_at = clamped_created_at.saturating_add(stories::STORY_WINDOW_SECS);
    let expires_at = first_tag_value(&rumor.tags, "expiration")
        .and_then(|s| s.parse::<u64>().ok())
        .map(|raw| raw.min(max_expires_at))
        .unwrap_or(max_expires_at);
    if expires_at <= now {
        return;
    }

    let Some(media) = rumor
        .tags
        .iter()
        .filter(|t| t.kind() == "imeta")
        .find_map(parse_encrypted_imeta_tag)
    else {
        return;
    };

    let is_video = kind == stories::KIND_SHORT_VIDEO || media.mime.starts_with("video/");
    let id = rumor.id.unwrap_or_else(|| rumor.compute_id()).to_hex();
    let overlays = stories::overlays_from_tags(kind, &rumor.tags);
    let content_warning = nip36::get_content_warning(&rumor.tags);
    let recipients: Vec<String> = rumor
        .tags
        .iter()
        .filter(|t| t.kind() == "p")
        .filter_map(|t| t.content())
        .filter_map(close_friends::normalize_hex_pubkey)
        .collect();

    let item = PrivateStoryRumor {
        id: id.clone(),
        author: rumor.pubkey.to_hex(),
        created_at: rumor.created_at.as_secs(),
        expires_at,
        is_video,
        caption: rumor.content.trim().to_string(),
        media,
        overlays,
        content_warning,
        recipients,
    };

    let changed = CLOSE_FRIENDS_STORIES.resolve().insert_entry(id, item);
    if changed {
        bump_revision();
    }
}

/// Snapshot all locally held Close Friends post and story [`EventId`]s without
/// subscribing reactively (safe inside NIP-59 demuxers and background ingestion).
pub fn known_close_friends_event_ids() -> HashSet<EventId> {
    let mut ids = HashSet::new();
    for id_hex in CLOSE_FRIENDS_POSTS.resolve().snapshot_entries().keys() {
        if let Ok(id) = EventId::from_hex(id_hex) {
            ids.insert(id);
        }
    }
    for id_hex in CLOSE_FRIENDS_STORIES.resolve().snapshot_entries().keys() {
        if let Ok(id) = EventId::from_hex(id_hex) {
            ids.insert(id);
        }
    }
    ids
}

/// Whether an unwrapped NIP-59 `kind 7` reaction or `kind 1111` comment rumor
/// targets Close Friends — admitted when it carries `["audience", "close-friends"]`
/// **OR** an `e`/`E` tag matches a known local Close Friends post/story ID.
pub fn is_known_close_friends_engagement(rumor: &nostr::event::UnsignedEvent) -> bool {
    if rumor.kind != Kind::Reaction && rumor.kind != Kind::Comment {
        return false;
    }
    let known_ids = known_close_friends_event_ids();
    is_close_friends_engagement_for(rumor, &known_ids)
}

/// Ingest an unwrapped private reaction (`kind 7`) or NIP-22 comment (`kind 1111`)
/// targeting a Close Friends photo or story.
pub fn ingest_unwrapped_interaction(unwrapped: &UnwrappedGift) {
    if unwrapped.sender != unwrapped.rumor.pubkey {
        return;
    }
    let known_ids = known_close_friends_event_ids();
    if !is_close_friends_engagement_for(&unwrapped.rumor, &known_ids) {
        return;
    }
    let sender_hex = unwrapped.sender.to_hex();
    if !is_sender_admitted(&sender_hex) {
        return;
    }
    let Some(target_id) = private_interaction_target_id_for(&unwrapped.rumor, &known_ids) else {
        return;
    };
    // Require the target to be an admitted Close Friends post or story we actually hold,
    // preventing unsolicited interactions from strangers evicting legitimate buckets.
    let target_known = CLOSE_FRIENDS_POSTS.resolve().peek_entry(&target_id).is_some()
        || CLOSE_FRIENDS_STORIES
            .resolve()
            .peek_entry(&target_id)
            .is_some();
    if !target_known {
        return;
    }

    let store = CLOSE_FRIENDS_INTERACTIONS.resolve();
    let mut bucket = store.peek_entry(&target_id).unwrap_or_default();
    let mut changed = false;

    if is_private_media_reaction_rumor_for(&unwrapped.rumor, &known_ids)
        && unwrapped.rumor.kind == Kind::Reaction
    {
        let emoji = if unwrapped.rumor.content.trim().is_empty() {
            "+".to_string()
        } else {
            unwrapped.rumor.content.trim().to_string()
        };
        let created_at = unwrapped.rumor.created_at.as_secs();
        if bucket.reactions.len() < MAX_REACTIONS_PER_TARGET
            && !bucket
                .reactions
                .iter()
                .any(|r| r.author == sender_hex && r.emoji == emoji)
        {
            bucket.reactions.push(PrivateReaction {
                author: sender_hex,
                emoji,
                created_at,
            });
            changed = true;
        }
    } else if is_private_media_comment_rumor_for(&unwrapped.rumor, &known_ids)
        && unwrapped.rumor.kind == Kind::Comment
    {
        let content = unwrapped.rumor.content.trim().to_string();
        if !content.is_empty() && bucket.comments.len() < MAX_COMMENTS_PER_TARGET {
            let comment_id = unwrapped
                .rumor
                .id
                .unwrap_or_else(|| unwrapped.rumor.compute_id())
                .to_hex();
            if !bucket.comments.iter().any(|c| c.id == comment_id) {
                bucket.comments.push(PrivateComment {
                    id: comment_id,
                    author: sender_hex,
                    content,
                    created_at: unwrapped.rumor.created_at.as_secs(),
                });
                bucket.comments.sort_compact_by_key(|c| c.created_at);
                changed = true;
            }
        }
    }

    if changed {
        store.insert_entry(target_id, bucket);
        bump_revision();
    }
}

/// Snapshot all currently held Close Friends photo posts sorted newest-first,
/// dropping any authored by newly blocked accounts.
pub fn snapshot_private_photos() -> Vec<PhotoPost> {
    let mut posts: Vec<PhotoPost> = CLOSE_FRIENDS_POSTS
        .resolve()
        .snapshot_entries()
        .into_values()
        .filter(|p| !content_policy::is_author_blocked_cached(&p.author))
        .collect();
    posts.sort_compact_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
    posts
}

/// Snapshot all non-expired Close Friends stories, dropping expired or blocked items.
pub fn snapshot_active_private_stories() -> Vec<PrivateStoryRumor> {
    let now = crate::platform::timestamp::now_secs();
    CLOSE_FRIENDS_STORIES
        .resolve()
        .snapshot_entries()
        .into_values()
        .filter(|s| s.expires_at > now && !content_policy::is_author_blocked_cached(&s.author))
        .collect()
}

/// Remove a locally ingested private story (e.g. after the author deletes it).
pub fn remove_private_story_local(story_id: &str) {
    if CLOSE_FRIENDS_STORIES.resolve().remove_entry(story_id).is_some() {
        bump_revision();
    }
}

/// Pure-memory reset called during logout / account switch (`account_reset.rs`).
/// Performs zero I/O; revokes all in-memory decrypted media `ObjectUrl`s.
pub fn reset_memory() {
    LIST_PUBLISH_GEN.fetch_add(1, Ordering::SeqCst);
    *CLOSE_FRIENDS_MEMBERS.write() = Vec::new();
    *CLOSE_FRIENDS_SYNC_STATE.write() = CloseFriendsSyncState::Idle;
    CLOSE_FRIENDS_POSTS.resolve().clear_entries();
    CLOSE_FRIENDS_STORIES.resolve().clear_entries();
    CLOSE_FRIENDS_INTERACTIONS.resolve().clear_entries();
    *CLOSE_FRIENDS_REVISION.write() = 0;
    media::clear_cache();
}

/// Delete per-pubkey local cache entries on logout (`account_reset.rs`).
pub fn clear_storage(pubkey: &str) {
    let key = list::storage_key_for(pubkey);
    let _ = crate::platform::storage::delete(&key);
}
