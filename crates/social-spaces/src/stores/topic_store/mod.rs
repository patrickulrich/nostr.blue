//! Topic Store
//! Handles NIP-73 hashtag topical communities (NIP-22 comments on external content)
//!
//! Uses NIP-73 hashtag identifiers (e.g., `#bitcoin`) for topic identity.
//! Also parses legacy URL-based events from local DB for backward compat.
//!
//! Event Kinds:
//! - 1111 (Kind::Comment): Topic posts & replies (NIP-22 with NIP-73 hashtag)
//! - 10073: User subscriptions (replaceable, `I` tags for subscribed topics)
//! - 7 (Kind::Reaction): Voting - "+" upvote, "-" downvote
//!
//! Submodules:
//! - `fetch` - Fetching topic posts, subscriptions, votes, discovery
//! - `publish` - Creating posts, replies, votes, subscriptions

use nostrblue_protocol::CompactSortExt;
mod fetch;
mod publish;

pub use fetch::*;
pub use publish::*;

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::num::NonZeroUsize;
use std::rc::Rc;
use std::sync::{LazyLock, Mutex};

pub const KIND_TOPIC_SUBSCRIPTION: u16 = 10073;

const LEGACY_TOPIC_URL_BASE: &str = "https://nostr.blue/topics/t/";

const HASHTAG_KIND: &str = "#";

fn url_to_topic(url: &str) -> Option<String> {
    url.strip_prefix(LEGACY_TOPIC_URL_BASE)
        .map(String::from)
}

fn is_topic_url(url: &str) -> bool {
    url.starts_with(LEGACY_TOPIC_URL_BASE)
}

const TOPIC_POSTS_CACHE_SIZE: usize = 500;
const TOPIC_VOTES_CACHE_SIZE: usize = 1000;
const DISCOVERED_TOPICS_CACHE_SIZE: usize = 200;

// --- Models ---

#[derive(Clone, Debug, PartialEq)]
pub struct TopicPost {
    pub id: String,
    pub pubkey: String,
    pub content: String,
    pub topic: String,
    pub subject: Option<String>,
    pub parent_id: Option<String>,
    pub parent_pubkey: Option<String>,
    pub is_root: bool,
    pub wire_kind: u16,
    pub pow_bits: u8,
    pub created_at: u64,
    pub event: NostrEvent,
}

/// Summary metrics for a thread card / Catalog tile (hydrated from fetched posts & replies).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TopicThreadSummary {
    pub reply_count: usize,
    pub image_count: usize,
    pub last_bump_at: u64,
    pub preview_image: Option<String>,
}

/// Anonymous posting identity mode (volatile RAM keys only — never persisted to disk).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AnonMode {
    #[default]
    Off,
    /// Stable ephemeral burner key per thread in volatile RAM (cleared on logout/reload).
    SessionPerThread,
    /// Brand-new single-use ephemeral burner key for this post only.
    FreshBurner,
}

/// Options controlling anonymous identity, NIP-13 PoW, and wire format (`kind 11` vs `1111`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TopicPublishOptions {
    pub anon_mode: AnonMode,
    pub pow_bits: u8,
    pub subject: Option<String>,
    /// When true on a new root thread, publishes a NIP-7D `kind 11` thread root instead of `kind 1111`.
    pub use_nip7d_thread: bool,
}

/// Volatile RAM-only ephemeral burner keys keyed by `"thread:<root_id>"` or `"board:<topic>"`.
/// NEVER written to `platform::storage` and wiped in `reset_account_state()`.
static ANON_SESSION_KEYS: LazyLock<Mutex<HashMap<String, Keys>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn resolve_anon_keys(mode: AnonMode, scope_key: &str) -> Keys {
    match mode {
        AnonMode::FreshBurner | AnonMode::Off => Keys::generate(),
        AnonMode::SessionPerThread => {
            let mut guard = ANON_SESSION_KEYS.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .entry(scope_key.to_string())
                .or_insert_with(Keys::generate)
                .clone()
        }
    }
}

pub fn clear_anon_session_keys() {
    ANON_SESSION_KEYS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

pub fn merge_pending_posts(
    mut posts: Signal<Vec<TopicPost>>,
    pending: Vec<TopicPost>,
) {
    if pending.is_empty() {
        return;
    }
    let mut current = posts.read().clone();
    let existing: HashSet<String> = current.iter().map(|p| p.id.clone()).collect();
    for p in pending {
        if !existing.contains(&p.id) {
            current.push(p);
        }
    }
    current.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    posts.set(current);
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VoteCounts {
    pub upvotes: u64,
    pub downvotes: u64,
    pub user_vote: Option<VoteDirection>,
}

impl VoteCounts {
    pub fn score(&self) -> i64 {
        self.upvotes as i64 - self.downvotes as i64
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoteDirection {
    Up,
    Down,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TopicInfo {
    pub name: String,
    pub post_count: usize,
    pub latest_post_at: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiscoverTopic {
    pub info: TopicInfo,
    pub preview_content: Option<String>,
    pub preview_author: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TopicThread {
    pub post: TopicPost,
    pub replies: Vec<Rc<TopicThread>>,
    pub depth: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScoredPost {
    pub post: TopicPost,
    pub score: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TopicMetadata {
    pub name: String,
    pub description: String,
    pub rules: String,
    pub created_at: u64,
    pub creator_pubkey: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchMode {
    Relay,
    Local,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TimeRange {
    #[default]
    All,
    Day,
    Week,
}

impl TimeRange {
    pub fn since_secs(&self) -> Option<u64> {
        let now = crate::platform::timestamp::now_secs();
        match self {
            TimeRange::All => None,
            TimeRange::Day => Some(now.saturating_sub(86400)),
            TimeRange::Week => Some(now.saturating_sub(7 * 86400)),
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            TimeRange::All => "All",
            TimeRange::Day => "24h",
            TimeRange::Week => "7d",
        }
    }
}

// --- Global Caches ---

/// Topic posts cache (keyed by event_id)
pub static TOPIC_POSTS_CACHE: LazyLock<Mutex<LruCache<String, TopicPost>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(TOPIC_POSTS_CACHE_SIZE).unwrap())));

/// Vote counts cache (keyed by event_id)
pub static TOPIC_VOTES_CACHE: LazyLock<Mutex<LruCache<String, VoteCounts>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(TOPIC_VOTES_CACHE_SIZE).unwrap())));

/// User's subscribed topics (whole-collection UI state rendered by TopicSidebar)
pub static SUBSCRIBED_TOPICS: GlobalSignal<BTreeSet<String>> = GlobalSignal::new(BTreeSet::new);

/// Discovered topics with metadata (migrated off `GlobalSignal<LruCache>` to O(1) `GlobalEntityStore`).
pub static DISCOVERED_TOPICS: GlobalEntityStore<String, TopicInfo> =
    Global::new(|| EntityMap::new(DISCOVERED_TOPICS_CACHE_SIZE));

/// Topic metadata cache (keyed by topic name, O(1) per-topic reactive)
const TOPIC_METADATA_CACHE_SIZE: usize = 100;
pub static TOPIC_METADATA_CACHE: GlobalEntityStore<String, TopicMetadata> =
    Global::new(|| EntityMap::new(TOPIC_METADATA_CACHE_SIZE));

/// Topic pins cache (keyed by topic name, value is vec of pinned event IDs)
const TOPIC_PINS_CACHE_SIZE: usize = 100;
pub static TOPIC_PINS_CACHE: LazyLock<Mutex<LruCache<String, Vec<String>>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(TOPIC_PINS_CACHE_SIZE).unwrap())));

/// Max pinned posts per topic
pub const MAX_PINS: usize = 3;

/// Loading state for topic subscriptions
pub static LOADING_SUBSCRIPTIONS: GlobalSignal<bool> = GlobalSignal::new(|| false);

/// Reset account-scoped topic state (logout / account switch).
pub fn reset_account_state() {
    clear_anon_session_keys();
    TOPIC_VOTES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    if dioxus::core::Runtime::try_current().is_some() {
        SUBSCRIBED_TOPICS.write().clear();
    }
}

/// Snapshot all discovered topics sorted by post count descending.
pub fn snapshot_discovered_topics(limit: usize) -> Vec<TopicInfo> {
    if dioxus::core::Runtime::try_current().is_none() {
        return Vec::new();
    }
    let mut list: Vec<TopicInfo> = DISCOVERED_TOPICS
        .resolve()
        .snapshot_entries()
        .into_values()
        .collect();
    list.sort_compact_by(|a, b| {
        b.post_count
            .cmp(&a.post_count)
            .then_with(|| a.name.cmp(&b.name))
    });
    list.truncate(limit);
    list
}

// --- Cache Accessors ---

pub fn get_cached_topic_metadata(topic: &str) -> Option<TopicMetadata> {
    dioxus::core::Runtime::try_current()?;
    TOPIC_METADATA_CACHE.resolve().get_tracked(topic)
}

pub fn get_cached_topic_post(event_id: &str) -> Option<TopicPost> {
    TOPIC_POSTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(event_id)
        .cloned()
}

pub fn cache_topic_post(post: TopicPost) {
    TOPIC_POSTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(post.id.clone(), post);
}

pub fn cache_topic_posts(posts: &[TopicPost]) {
    let mut cache = TOPIC_POSTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for post in posts {
        cache.put(post.id.clone(), post.clone());
    }
}

pub fn get_cached_votes(event_id: &str) -> Option<VoteCounts> {
    TOPIC_VOTES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(event_id)
        .cloned()
}

pub fn cache_votes(event_id: &str, counts: VoteCounts) {
    TOPIC_VOTES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(event_id.to_string(), counts);
}

pub fn is_topic_subscribed(topic: &str) -> bool {
    SUBSCRIBED_TOPICS.read().contains(topic)
}

pub fn get_subscribed_topic_names() -> Vec<String> {
    SUBSCRIBED_TOPICS.read().iter().cloned().collect()
}

// --- Parsing ---

/// Parse a NIP-22 `kind 1111` topic post/reply OR a NIP-7D `kind 11` thread root into a `TopicPost`.
pub fn parse_topic_post(event: &NostrEvent) -> Option<TopicPost> {
    let kind_u16 = event.kind.as_u16();
    let id_hex = event.id.to_hex();
    let pow_bits = nostrblue_protocol::topics::leading_pow_zero_bits(&id_hex);

    if kind_u16 == nostrblue_protocol::topics::KIND_NIP7D_THREAD {
        let topic = nostrblue_protocol::topics::extract_nip7d_topic(event)?;
        let subject = nostrblue_protocol::topics::extract_nip7d_subject(event);
        return Some(TopicPost {
            id: id_hex,
            pubkey: event.pubkey.to_hex(),
            content: event.content.clone(),
            topic,
            subject,
            parent_id: None,
            parent_pubkey: None,
            is_root: true,
            wire_kind: kind_u16,
            pow_bits,
            created_at: event.created_at.as_secs(),
            event: event.clone(),
        });
    }

    if event.kind != Kind::Comment {
        return None;
    }

    // Check for NIP-7D reply (`K = 11` and `E = <root_id>`) OR NIP-22 `#topic` post/reply.
    let is_nip7d_reply = event.tags.iter().any(|t| {
        t.single_letter_tag() == Some(SingleLetterTag::from_char('K').unwrap())
            && t.content() == Some("11")
    });
    let topic = extract_topic_name(event).or_else(|| {
        if is_nip7d_reply {
            nostrblue_protocol::topics::extract_nip7d_topic(event)
                .or_else(|| Some("general".to_string()))
        } else {
            None
        }
    })?;

    let parent_id = event
        .tags
        .iter()
        .find(|t| t.single_letter_tag() == Some(SingleLetterTag::from_char('e').unwrap()))
        .or_else(|| {
            event
                .tags
                .iter()
                .find(|t| t.single_letter_tag() == Some(SingleLetterTag::from_char('E').unwrap()))
        })
        .and_then(|t| t.content())
        .map(|s| s.to_string());

    let parent_pubkey = if parent_id.is_some() {
        event
            .tags
            .iter()
            .rfind(|t| t.kind() == "p")
            .and_then(|t| t.content())
            .map(|s| s.to_string())
    } else {
        None
    };

    let is_root = parent_id.is_none();
    let subject = nostrblue_protocol::topics::extract_nip7d_subject(event);

    Some(TopicPost {
        id: id_hex,
        pubkey: event.pubkey.to_hex(),
        content: event.content.clone(),
        topic,
        subject,
        parent_id,
        parent_pubkey,
        is_root,
        wire_kind: kind_u16,
        pow_bits,
        created_at: event.created_at.as_secs(),
        event: event.clone(),
    })
}

/// Compute real `TopicThreadSummary` metrics per root post from a mixed batch of roots + replies.
pub fn summarize_threads(posts: &[TopicPost]) -> HashMap<String, TopicThreadSummary> {
    let mut summaries: HashMap<String, TopicThreadSummary> = HashMap::new();
    for p in posts {
        let root_id = if p.is_root {
            p.id.clone()
        } else {
            p.event
                .tags
                .iter()
                .find(|t| t.single_letter_tag() == Some(SingleLetterTag::from_char('E').unwrap()))
                .and_then(|t| t.content())
                .map(str::to_string)
                .or_else(|| p.parent_id.clone())
                .unwrap_or_else(|| p.id.clone())
        };
        let entry = summaries.entry(root_id).or_default();
        if p.created_at > entry.last_bump_at {
            entry.last_bump_at = p.created_at;
        }
        if !p.is_root {
            entry.reply_count += 1;
        }
        if let Some(img) = nostrblue_protocol::topics::extract_first_image_url(&p.event) {
            entry.image_count += 1;
            if entry.preview_image.is_none() || p.is_root {
                entry.preview_image = Some(img);
            }
        }
    }
    summaries
}

/// Parse kind 10073 subscription event into a list of topic names
pub fn parse_subscriptions(event: &NostrEvent) -> Vec<String> {
    if event.kind != Kind::Custom(KIND_TOPIC_SUBSCRIPTION) {
        return Vec::new();
    }

    event
        .tags
        .iter()
        .filter_map(|tag| {
            if let Ok(Nip22Tag::ExternalContent {
                content,
                uppercase: true,
                ..
            }) = Nip22Tag::try_from(tag)
            {
                match content {
                    ExternalContentId::Url(url) => url_to_topic(url.as_str()),
                    ExternalContentId::Hashtag(name) => Some(name.clone()),
                    _ => None,
                }
            } else {
                None
            }
        })
        .collect()
}

/// Parse a kind 7 reaction event for vote direction
pub fn parse_vote(event: &NostrEvent) -> Option<(String, VoteDirection)> {
    if event.kind != Kind::Reaction {
        return None;
    }

    let target_id = event
        .tags
        .iter()
        .find(|t| t.kind() == "e")
        .and_then(|t| t.content())
        .map(|s| s.to_string())?;

    let direction = match event.content.as_str() {
        "+" => VoteDirection::Up,
        "-" => VoteDirection::Down,
        _ => return None,
    };

    Some((target_id, direction))
}

pub fn topic_metadata_d_tag(topic: &str) -> String {
    format!("nostr.blue/topic-meta:{}", topic.to_lowercase())
}

pub fn topic_pins_d_tag(topic: &str) -> String {
    format!("nostr.blue/topic-pins:{}", topic.to_lowercase())
}

/// Parse kind 30078 metadata events, ignoring invalid `created_at == 0` timestamps,
/// deduplicating per author by newest revision, and prioritizing the signed-in user,
/// then WoT-trusted authors, then the newest valid revision.
pub fn parse_topic_metadata(events: &[NostrEvent], topic: &str) -> Option<TopicMetadata> {
    let mut latest_by_author: HashMap<String, (u64, EventId, TopicMetadata)> = HashMap::new();
    for event in events {
        let created_at = event.created_at.as_secs();
        if created_at == 0 {
            continue;
        }
        let parsed: serde_json::Value =
            serde_json::from_str(&event.content).unwrap_or(serde_json::Value::Null);
        let desc = parsed
            .as_object()
            .and_then(|o| o.get("description"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let rules = parsed
            .as_object()
            .and_then(|o| o.get("rules"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let pubkey_hex = event.pubkey.to_hex();
        let meta = TopicMetadata {
            name: topic.to_string(),
            description: desc,
            rules,
            created_at,
            creator_pubkey: pubkey_hex.clone(),
        };

        latest_by_author
            .entry(pubkey_hex)
            .and_modify(|cur| {
                if (created_at, std::cmp::Reverse(event.id))
                    > (cur.0, std::cmp::Reverse(cur.1))
                {
                    *cur = (created_at, event.id, meta.clone());
                }
            })
            .or_insert((created_at, event.id, meta));
    }

    let self_pk = if dioxus::core::Runtime::try_current().is_some() {
        crate::stores::auth_store::get_pubkey().map(|s| s.to_ascii_lowercase())
    } else {
        None
    };

    latest_by_author
        .into_values()
        .max_by(|(ts_a, id_a, meta_a), (ts_b, id_b, meta_b)| {
            let self_a = self_pk.as_deref() == Some(meta_a.creator_pubkey.as_str());
            let self_b = self_pk.as_deref() == Some(meta_b.creator_pubkey.as_str());
            let wot_a = crate::stores::social::wot_store::is_known_or_trusted(
                &meta_a.creator_pubkey,
            );
            let wot_b = crate::stores::social::wot_store::is_known_or_trusted(
                &meta_b.creator_pubkey,
            );
            (self_a, wot_a, *ts_a, std::cmp::Reverse(*id_a))
                .cmp(&(self_b, wot_b, *ts_b, std::cmp::Reverse(*id_b)))
        })
        .map(|(_, _, meta)| meta)
}

// --- Helpers ---

/// Check if an event is a topic post (`kind 1111` NIP-22 hashtag or `kind 11` NIP-7D thread).
pub fn is_topic_post(event: &NostrEvent) -> bool {
    if event.kind.as_u16() == nostrblue_protocol::topics::KIND_NIP7D_THREAD {
        return nostrblue_protocol::topics::extract_nip7d_topic(event).is_some();
    }
    event.kind == Kind::Comment
        && event.tags.iter().any(|tag| {
            match Nip22Tag::try_from(tag) {
                Ok(Nip22Tag::ExternalContent {
                    content: ExternalContentId::Hashtag(_),
                    ..
                }) => true,
                Ok(Nip22Tag::ExternalContent {
                    content: ExternalContentId::Url(url),
                    ..
                }) => is_topic_url(url.as_str()),
                _ => false,
            }
        })
}

/// Extract topic name from a topic post event (prefer uppercase I tag = root)
pub fn extract_topic_name(event: &NostrEvent) -> Option<String> {
    for tag in event.tags.iter() {
        if let Ok(Nip22Tag::ExternalContent {
            content: ExternalContentId::Hashtag(name),
            uppercase: true,
            ..
        }) = Nip22Tag::try_from(tag)
        {
            return Some(name.clone());
        }
    }
    for tag in event.tags.iter() {
        if let Ok(Nip22Tag::ExternalContent {
            content: ExternalContentId::Hashtag(name),
            ..
        }) = Nip22Tag::try_from(tag)
        {
            return Some(name.clone());
        }
    }
    for tag in event.tags.iter() {
        if let Ok(Nip22Tag::ExternalContent {
            content: ExternalContentId::Url(url),
            uppercase: true,
            ..
        }) = Nip22Tag::try_from(tag)
            && let Some(name) = url_to_topic(url.as_str()) {
                return Some(name);
            }
    }
    for tag in event.tags.iter() {
        if let Ok(Nip22Tag::ExternalContent {
            content: ExternalContentId::Url(url),
            ..
        }) = Nip22Tag::try_from(tag)
            && let Some(name) = url_to_topic(url.as_str()) {
                return Some(name);
            }
    }
    None
}

// --- Filter Builders ---

/// Filter for topic posts in a specific topic (uses NIP-73 hashtag identifiers)
pub fn topic_posts_filter(topic: &str, limit: usize, until: Option<u64>) -> Filter {
    let hashtag = format!("#{}", topic);
    let mut filter = Filter::new()
        .kind(Kind::Comment)
        .custom_tags(SingleLetterTag::from_char('I').unwrap(), [hashtag])
        .custom_tag(SingleLetterTag::from_char('K').unwrap(), HASHTAG_KIND.to_string())
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    filter
}

/// Filter for recent topic posts across all topics (global feed via #K hashtag)
pub fn recent_topic_posts_filter(limit: usize, until: Option<u64>, since: Option<u64>) -> Filter {
    let mut filter = Filter::new()
        .kind(Kind::Comment)
        .custom_tag(SingleLetterTag::from_char('K').unwrap(), HASHTAG_KIND.to_string())
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    if let Some(ts) = since {
        filter = filter.since(Timestamp::from(ts));
    }
    filter
}

/// Filter for user's topic subscriptions (kind 10073)
pub fn subscriptions_filter(pubkey: PublicKey) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_TOPIC_SUBSCRIPTION))
        .author(pubkey)
        .limit(1)
}

/// Filter for votes on specific events
pub fn votes_filter(event_ids: Vec<EventId>) -> Filter {
    Filter::new().kind(Kind::Reaction).events(event_ids)
}

/// Filter for replies to a specific post
pub fn post_replies_filter(post_id: &str, limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Comment)
        .custom_tag(SingleLetterTag::from_char('e').unwrap(), post_id)
        .limit(limit)
}

// --- Thread Tree ---

/// Extract the root external content ID (uppercase I tag) from an event.
/// Used when replying to preserve the original root for thread consistency.
pub fn extract_root_external_content(event: &NostrEvent) -> Option<ExternalContentId> {
    event.tags.iter().find_map(|tag| {
        if let Ok(Nip22Tag::ExternalContent {
            content,
            uppercase: true,
            ..
        }) = Nip22Tag::try_from(tag)
        {
            match &content {
                ExternalContentId::Hashtag(_) => Some(content.clone()),
                ExternalContentId::Url(url) => {
                    if is_topic_url(url.as_str()) {
                        Some(content.clone())
                    } else {
                        None
                    }
                }
                _ => None,
            }
        } else {
            None
        }
    })
}

/// Build a thread tree from flat posts list.
pub fn build_topic_thread_tree(posts: Vec<TopicPost>) -> Vec<Rc<TopicThread>> {
    build_topic_thread_tree_impl(None, posts)
}

/// Build a thread tree rooted under a thread OP's `root_id`.
///
/// Direct replies to `root_id`, replies without a `parent_id`, and replies whose
/// parent was not fetched in `posts` attach at depth 0 under the thread OP.
pub fn build_topic_thread_tree_for_root(root_id: &str, posts: Vec<TopicPost>) -> Vec<Rc<TopicThread>> {
    build_topic_thread_tree_impl(Some(root_id), posts)
}

fn build_topic_thread_tree_impl(
    root_id: Option<&str>,
    posts: Vec<TopicPost>,
) -> Vec<Rc<TopicThread>> {
    let present_ids: std::collections::HashSet<String> =
        posts.iter().map(|p| p.id.clone()).collect();
    let mut children_map: HashMap<Option<String>, Vec<TopicPost>> = HashMap::new();
    for post in posts {
        let effective_parent = match post.parent_id.as_deref() {
            Some(pid)
                if pid != post.id
                    && root_id != Some(pid)
                    && present_ids.contains(pid) =>
            {
                Some(pid.to_string())
            }
            _ => None,
        };
        children_map.entry(effective_parent).or_default().push(post);
    }
    // Sort children by created_at ascending (oldest first)
    for posts_vec in children_map.values_mut() {
        posts_vec.sort_compact_by_key(|a| a.created_at);
    }

    fn build_tree(
        parent_id: Option<String>,
        map: &HashMap<Option<String>, Vec<TopicPost>>,
        depth: usize,
        max_depth: usize,
        visiting: &mut std::collections::HashSet<String>,
    ) -> Vec<Rc<TopicThread>> {
        if depth > max_depth {
            return Vec::new();
        }
        map.get(&parent_id)
            .map(|posts| {
                posts
                    .iter()
                    .filter_map(|post| {
                        if !visiting.insert(post.id.clone()) {
                            return None;
                        }
                        let replies =
                            build_tree(Some(post.id.clone()), map, depth + 1, max_depth, visiting);
                        visiting.remove(&post.id);
                        Some(Rc::new(TopicThread {
                            post: post.clone(),
                            replies,
                            depth,
                        }))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    let mut visiting = std::collections::HashSet::new();
    let mut tree = build_tree(None, &children_map, 0, 10, &mut visiting);
    tree.sort_compact_by_key(|b| std::cmp::Reverse(b.post.created_at));
    tree
}

// --- Hot Score ---

/// Compute a "hot" ranking score for a post (higher = hotter)
/// Balances engagement with time decay
pub fn compute_hot_score(
    votes: &VoteCounts,
    reply_count: usize,
    zap_sats: u64,
    created_at: u64,
    now: u64,
) -> f64 {
    let engagement = (zap_sats as f64 * 0.1)
        + (votes.upvotes as f64 - votes.downvotes as f64)
        + (reply_count as f64 * 2.0);
    let hours_age = (now.saturating_sub(created_at)) as f64 / 3600.0;
    engagement / (hours_age + 2.0).powf(1.5)
}
