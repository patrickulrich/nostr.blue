//! Community Store
//! Handles NIP-72 Moderated Communities - caching, filtering, and state management
//!
//! NIP-72 Event Kinds:
//! - 34550: Community definition (addressable)
//! - 4550: Moderator approval events
//! - 4551: Post removal events
//! - 1111: Posts/comments (NIP-22)
//! - 34551: Approved members list
//!
//! Submodules:
//! - `fetch` - Fetching communities, posts, members, join requests
//! - `publish` - Creating communities, posting, approvals, membership management
#![allow(dead_code)]
#![allow(unused_imports)]

mod fetch;
mod publish;

pub use fetch::*;
pub use publish::*;

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::utils::event::{first_tag_value};
use crate::utils::format::truncate_pubkey;
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

pub const KIND_COMMUNITY_DEFINITION: u16 = 34550;
pub const KIND_COMMUNITY_POST: u16 = 1111;
pub const KIND_APPROVAL: u16 = 4550;
pub const KIND_REMOVAL: u16 = 4551;
pub const KIND_APPROVED_MEMBERS: u16 = 34551;
pub const KIND_JOIN_REQUEST: u16 = 4552;
pub const KIND_DECLINED_MEMBERS: u16 = 4553;
pub const KIND_BANNED_MEMBERS: u16 = 4554;

const COMMUNITY_CACHE_SIZE: usize = 100;
const POST_CACHE_SIZE: usize = 500;

#[derive(Clone, Debug, PartialEq)]
pub struct Community {
    pub id: String,
    pub pubkey: String,
    pub d_tag: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub image: Option<String>,
    pub banner: Option<String>,
    pub rules: Option<String>,
    pub moderators: Vec<String>,
    pub a_tag: String,
    pub naddr: String,
    pub created_at: u64,
    pub event: NostrEvent,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommunityPost {
    pub id: String,
    pub pubkey: String,
    pub content: String,
    pub community_a_tag: String,
    pub parent_id: Option<String>,
    pub parent_pubkey: Option<String>,
    pub kind: u16,
    pub created_at: u64,
    pub event: NostrEvent,
    pub approval_status: ApprovalStatus,
    pub is_top_level: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ApprovalStatus {
    AutoApproved(AutoApprovalReason),
    Approved(Vec<Approval>),
    Pending,
    Removed(Removal),
}

#[derive(Clone, Debug, PartialEq)]
pub enum AutoApprovalReason {
    Owner,
    Moderator,
    ApprovedMember,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Approval {
    pub event_id: String,
    pub moderator_pubkey: String,
    pub approved_at: u64,
    /// `a` tag of the approval event naming the community it was issued in.
    /// `None` when the emitter omitted it.
    pub community_a_tag: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Removal {
    pub event_id: String,
    pub moderator_pubkey: String,
    pub removed_at: u64,
    pub reason: Option<String>,
    /// `a` tag of the removal event naming the community it was issued in.
    /// `None` when the emitter omitted it.
    pub community_a_tag: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum UserRole {
    Owner,
    Moderator,
    ApprovedMember,
    Pending,
    Declined,
    Visitor,
}

/// Membership status for a user in a community (more detailed than UserRole)
#[derive(Clone, Debug, PartialEq)]
pub enum MembershipStatus {
    Owner,
    Moderator,
    Member,
    Pending {
        request_id: String,
        requested_at: u64,
    },
    Declined {
        reason: Option<String>,
    },
    Banned {
        reason: Option<String>,
    },
    None,
}

/// Join request event (kind 4552)
#[derive(Clone, Debug, PartialEq)]
pub struct JoinRequest {
    pub id: String,
    pub community_a_tag: String,
    pub user_pubkey: String,
    pub reason: Option<String>,
    pub created_at: u64,
    pub event: Option<NostrEvent>,
}

/// Community with membership context (for display with role badges)
#[derive(Clone, Debug, PartialEq)]
pub struct CommunityWithMembership {
    pub community: Community,
    pub membership_status: MembershipStatus,
    pub is_pinned: bool,
    pub pending_request_count: Option<u32>,
}

/// Represents a post with its nested replies (for threaded display)
#[derive(Clone, Debug)]
pub struct CommunityThread {
    pub post: CommunityPost,
    pub replies: Vec<CommunityThread>,
    pub depth: usize,
}

const MEMBERSHIP_CACHE_SIZE: usize = 200;

/// Community definitions cache (keyed by a_tag)
pub static COMMUNITIES_CACHE: LazyLock<Mutex<LruCache<String, Community>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(COMMUNITY_CACHE_SIZE).unwrap())));

/// Posts cache (keyed by event_id)
pub static POSTS_CACHE: LazyLock<Mutex<LruCache<String, CommunityPost>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(POST_CACHE_SIZE).unwrap())));

type CommunityPostKey = (String, String);

/// Approvals cache (keyed by `(community_a_tag, post_event_id)` -> deduplicated `Vec<Approval>`)
pub static APPROVALS_CACHE: LazyLock<Mutex<HashMap<CommunityPostKey, Vec<Approval>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Removals cache (keyed by `(community_a_tag, post_event_id)` -> newest valid `Removal`)
pub static REMOVALS_CACHE: LazyLock<Mutex<HashMap<CommunityPostKey, Removal>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Approved members by community (a_tag -> Set of pubkeys, O(1) per-community reactive)
pub static APPROVED_MEMBERS_CACHE: GlobalEntityStore<String, HashSet<String>> =
    Global::new(|| EntityMap::new(MEMBERSHIP_CACHE_SIZE));

/// Pending join requests by community (a_tag -> Vec<JoinRequest>)
pub static PENDING_JOIN_REQUESTS_CACHE: LazyLock<Mutex<HashMap<String, Vec<JoinRequest>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// User's own pending join requests (a_tag -> JoinRequest, O(1) per-community reactive)
pub static USER_PENDING_REQUESTS: GlobalEntityStore<String, JoinRequest> =
    Global::new(|| EntityMap::new(MEMBERSHIP_CACHE_SIZE));

/// Declined members by community (a_tag -> Set of pubkeys, O(1) per-community reactive)
pub static DECLINED_MEMBERS_CACHE: GlobalEntityStore<String, HashSet<String>> =
    Global::new(|| EntityMap::new(MEMBERSHIP_CACHE_SIZE));

/// Banned members by community (a_tag -> Set of pubkeys, O(1) per-community reactive)
pub static BANNED_MEMBERS_CACHE: GlobalEntityStore<String, HashSet<String>> =
    Global::new(|| EntityMap::new(MEMBERSHIP_CACHE_SIZE));

/// Whether community store is initialized
pub static COMMUNITY_INITIALIZED: GlobalSignal<bool> = GlobalSignal::new(|| false);

/// Loading state
pub static LOADING_COMMUNITIES: GlobalSignal<bool> = GlobalSignal::new(|| false);
pub static LOADING_POSTS: GlobalSignal<bool> = GlobalSignal::new(|| false);

/// Reset account-scoped community state (logout / account switch).
pub fn reset_account_state() {
    if dioxus_core::Runtime::try_current().is_some() {
        USER_PENDING_REQUESTS.resolve().clear_entries();
        *COMMUNITY_INITIALIZED.write() = false;
    }
}

/// Get a community from cache by a_tag
pub fn get_cached_community(a_tag: &str) -> Option<Community> {
    COMMUNITIES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(a_tag)
        .cloned()
}

/// Get a community from cache by naddr
pub fn get_cached_community_by_naddr(naddr: &str) -> Option<Community> {
    let cache = COMMUNITIES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .find(|(_, comm)| comm.naddr == naddr)
        .map(|(_, comm)| comm.clone())
}

/// Cache a community
pub fn cache_community(community: Community) {
    COMMUNITIES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(community.a_tag.clone(), community);
}

/// Cache multiple communities
pub fn cache_communities(communities: &[Community]) {
    let mut cache = COMMUNITIES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for community in communities {
        cache.put(community.a_tag.clone(), community.clone());
    }
}

/// Get a post from cache by event_id
pub fn get_cached_post(event_id: &str) -> Option<CommunityPost> {
    POSTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(event_id)
        .cloned()
}

/// Cache a post
pub fn cache_post(post: CommunityPost) {
    POSTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(post.id.clone(), post);
}

/// Cache multiple posts
pub fn cache_posts(posts: &[CommunityPost]) {
    let mut cache = POSTS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for post in posts {
        cache.put(post.id.clone(), post.clone());
    }
}

/// Get all cached communities
pub fn get_all_cached_communities() -> Vec<Community> {
    let cache = COMMUNITIES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    cache.iter().map(|(_, comm)| comm.clone()).collect()
}

/// Parse community definition (kind 34550)
pub fn parse_community_event(event: &NostrEvent) -> Option<Community> {
    use nostr_sdk::prelude::{SingleLetterTag};
    if event.kind.as_u16() != KIND_COMMUNITY_DEFINITION {
        return None;
    }
    let d_tag = event
        .tags
        .iter()
        .find(|t| t.kind() == "d")
        .and_then(|t| t.content())
        .map(|s| s.to_string())?;
    let name = first_tag_value(&event.tags, "name");
    let description = first_tag_value(&event.tags, "description");
    let image = first_tag_value(&event.tags, "image");
    let banner = first_tag_value(&event.tags, "banner");
    let rules = first_tag_value(&event.tags, "rules");
    let moderators: Vec<String> = event
        .tags
        .iter()
        .filter(|t| t.kind() == "p")
        .filter(|t| {
            let slice = t.as_slice();
            slice.get(3).map(|s| s.as_str()) == Some("moderator")
        })
        .filter_map(|t| t.content().map(|s| s.to_string()))
        .collect();
    let a_tag = format!(
        "{}:{}:{}",
        KIND_COMMUNITY_DEFINITION,
        event.pubkey.to_hex(),
        d_tag,
    );
    let naddr = match Coordinate::new(Kind::Custom(KIND_COMMUNITY_DEFINITION), event.pubkey)
        .identifier(&d_tag)
        .to_bech32()
    {
        Ok(n) => n,
        Err(_) => return None,
    };
    Some(Community {
        id: event.id.to_hex(),
        pubkey: event.pubkey.to_hex(),
        d_tag,
        name,
        description,
        image,
        banner,
        rules,
        moderators,
        a_tag,
        naddr,
        created_at: event.created_at.as_secs(),
        event: event.clone(),
    })
}

/// Parse community post (kind 1111 or 1)
pub fn parse_community_post(event: &NostrEvent, community_a_tag: &str) -> Option<CommunityPost> {
    let kind = event.kind.as_u16();
    if kind != KIND_COMMUNITY_POST && kind != 1 {
        return None;
    }
    let big_a_tag = extract_uppercase_tag(&event.tags, "A");
    let small_a_tag = event
        .tags
        .iter()
        .find(|t| t.kind() == "a")
        .and_then(|t| t.content())
        .map(|s| s.to_string());
    let post_community = big_a_tag.as_ref().or(small_a_tag.as_ref());
    if post_community != Some(&community_a_tag.to_string()) {
        return None;
    }
    let is_top_level =
        big_a_tag == small_a_tag || event.tags.iter().all(|t| t.kind() != "e");
    let parent_id = if is_top_level {
        None
    } else {
        event
            .tags
            .iter()
            .find(|t| t.kind() == "e")
            .and_then(|t| t.content())
            .map(|s| s.to_string())
    };
    let parent_pubkey = if !is_top_level {
        event
            .tags
            .iter()
            .rfind(|t| t.kind() == "p")
            .and_then(|t| t.content())
            .map(|s| s.to_string())
    } else {
        None
    };
    Some(CommunityPost {
        id: event.id.to_hex(),
        pubkey: event.pubkey.to_hex(),
        content: event.content.clone(),
        community_a_tag: community_a_tag.to_string(),
        parent_id,
        parent_pubkey,
        kind,
        created_at: event.created_at.as_secs(),
        event: event.clone(),
        approval_status: ApprovalStatus::Pending,
        is_top_level,
    })
}

/// Parse approval event (kind 4550)
pub fn parse_approval_event(event: &NostrEvent) -> Option<(String, Approval)> {
    if event.kind.as_u16() != KIND_APPROVAL {
        return None;
    }
    let post_id = event
        .tags
        .iter()
        .find(|t| t.kind() == "e")
        .and_then(|t| t.content())
        .map(|s| s.to_string())?;
    Some((
        post_id,
        Approval {
            event_id: event.id.to_hex(),
            moderator_pubkey: event.pubkey.to_hex(),
            approved_at: event.created_at.as_secs(),
            community_a_tag: moderation_community_a_tag(event),
        },
    ))
}

/// Parse removal event (kind 4551)
pub fn parse_removal_event(event: &NostrEvent) -> Option<(String, Removal)> {
    if event.kind.as_u16() != KIND_REMOVAL {
        return None;
    }
    let post_id = event
        .tags
        .iter()
        .find(|t| t.kind() == "e")
        .and_then(|t| t.content())
        .map(|s| s.to_string())?;
    Some((
        post_id,
        Removal {
            event_id: event.id.to_hex(),
            moderator_pubkey: event.pubkey.to_hex(),
            removed_at: event.created_at.as_secs(),
            reason: if event.content.is_empty() {
                None
            } else {
                Some(event.content.clone())
            },
            community_a_tag: moderation_community_a_tag(event),
        },
    ))
}

/// `a` tag of a moderation event (kind 4550/4551): the coordinate of the
/// community it was issued in, when the emitter included one.
fn moderation_community_a_tag(event: &NostrEvent) -> Option<String> {
    event
        .tags
        .iter()
        .find(|t| t.kind() == "a")
        .and_then(|t| t.content())
        .map(|s| s.to_string())
}

/// Whether `moderator_pubkey` may moderate `community`: its owner or one of
/// the moderators `p`-tagged in the definition event.
///
/// Case-insensitive on purpose: the definition's `pubkey` and every
/// moderation-event author are normalised to lowercase hex by `to_hex()`,
/// while `moderators` entries are stored verbatim as tagged, so a
/// differently-cased `p` tag must still match.
pub fn is_community_moderator(moderator_pubkey: &str, community: &Community) -> bool {
    community.pubkey.eq_ignore_ascii_case(moderator_pubkey)
        || community
            .moderators
            .iter()
            .any(|m| m.eq_ignore_ascii_case(moderator_pubkey))
}

/// Parse deduplicated valid pubkeys of the community owner and all moderators.
pub fn community_moderator_pubkeys(community: &Community) -> Vec<PublicKey> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in std::iter::once(community.pubkey.as_str())
        .chain(community.moderators.iter().map(String::as_str))
    {
        if let Ok(pk) = PublicKey::parse(raw)
            && seen.insert(pk)
        {
            out.push(pk);
        }
    }
    out
}

/// Whether a moderation event (kind 4550/4551) is bound to `community`.
///
/// Per NIP-72, moderation events MUST carry an `a` tag naming the community
/// coordinate; events omitting `a` or naming a different community are rejected.
pub fn moderation_event_targets_community(
    issued_in: Option<&str>,
    community: &Community,
) -> bool {
    matches!(issued_in, Some(a_tag) if a_tag == community.a_tag)
}

/// Whether a cached removal may hide a post in `community`. It must come
/// from someone allowed to moderate this community AND name this community;
/// anything else (a kind 4551 forged by a third party, a removal issued in a
/// different community) is ignored.
pub fn removal_applies_to_community(removal: &Removal, community: &Community) -> bool {
    is_community_moderator(&removal.moderator_pubkey, community)
        && moderation_event_targets_community(removal.community_a_tag.as_deref(), community)
}

/// Whether a cached approval counts in `community` (same rules as
/// [`removal_applies_to_community`]).
pub fn approval_applies_to_community(approval: &Approval, community: &Community) -> bool {
    is_community_moderator(&approval.moderator_pubkey, community)
        && moderation_event_targets_community(approval.community_a_tag.as_deref(), community)
}

/// `p`-tag pubkeys of a NIP-72 members-list event (kinds 34551/34553/34554),
/// normalised to lowercase hex. Entries that are not valid hex pubkeys are
/// dropped.
pub fn member_list_pubkeys(event: &NostrEvent) -> Vec<String> {
    event
        .tags
        .iter()
        .filter(|t| t.kind() == "p")
        .filter_map(|t| t.content())
        .filter_map(|pubkey| PublicKey::from_hex(pubkey).ok())
        .map(|pubkey| pubkey.to_hex())
        .collect()
}

/// The newest owner-authored members-list event in a relay response.
/// Relays are untrusted: events signed by anyone other than `owner` are
/// dropped, and when several relays each answer their own copy the newest
/// `created_at` wins (these lists are replaceable events).
pub fn newest_members_list_event(
    events: Vec<NostrEvent>,
    owner: PublicKey,
) -> Option<NostrEvent> {
    events
        .into_iter()
        .filter(|event| event.pubkey == owner)
        .max_by_key(|event| event.created_at)
}

/// Helper to extract uppercase tags (A, K, P for NIP-22)
fn extract_uppercase_tag(tags: &Tags, tag_name: &str) -> Option<String> {
    tags.iter()
        .find(|t| {
            let slice = t.as_slice();
            slice.first().map(|s| s.as_str()) == Some(tag_name)
        })
        .and_then(|t| {
            let slice = t.as_slice();
            slice.get(1).map(|s| s.to_string())
        })
}

/// Parse join request event (kind 4552)
pub fn parse_join_request(event: &NostrEvent) -> Option<JoinRequest> {
    if event.kind.as_u16() != KIND_JOIN_REQUEST {
        return None;
    }
    let community_a_tag = event
        .tags
        .iter()
        .find(|t| t.kind() == "a")
        .and_then(|t| t.content())
        .map(|s| s.to_string())?;
    Some(JoinRequest {
        id: event.id.to_hex(),
        community_a_tag,
        user_pubkey: event.pubkey.to_hex(),
        reason: if event.content.is_empty() {
            None
        } else {
            Some(event.content.clone())
        },
        created_at: event.created_at.as_secs(),
        event: Some(event.clone()),
    })
}

/// Determine user's role in a community
pub fn get_user_role(user_pubkey: &str, community: &Community) -> UserRole {
    if community.pubkey == user_pubkey {
        return UserRole::Owner;
    }
    if community.moderators.contains(&user_pubkey.to_string()) {
        return UserRole::Moderator;
    }
    if dioxus_core::Runtime::try_current().is_some()
        && let Some(members) = APPROVED_MEMBERS_CACHE.resolve().get_tracked(&community.a_tag)
        && members.contains(user_pubkey)
    {
        return UserRole::ApprovedMember;
    }
    UserRole::Visitor
}

/// Cache a validated NIP-72 removal for `(community.a_tag, post_id)`.
///
/// Untrusted or cross-community removals are dropped immediately, and among
/// valid removals the newest `(removed_at, Reverse(event_id))` wins so an older
/// or forged removal can never overwrite a moderator's active removal.
pub(super) fn cache_validated_removal(
    removals_cache: &mut HashMap<(String, String), Removal>,
    community: &Community,
    post_id: String,
    removal: Removal,
) {
    if !removal_applies_to_community(&removal, community) {
        return;
    }
    let key = (community.a_tag.clone(), post_id);
    let replace = removals_cache.get(&key).is_none_or(|cur| {
        removal.removed_at > cur.removed_at
            || (removal.removed_at == cur.removed_at && removal.event_id < cur.event_id)
    });
    if replace {
        removals_cache.insert(key, removal);
    }
}

/// Cache a validated NIP-72 approval for `(community.a_tag, post_id)`,
/// deduplicating by `approval.event_id`.
pub(super) fn cache_validated_approval(
    approvals_cache: &mut HashMap<(String, String), Vec<Approval>>,
    community: &Community,
    post_id: String,
    approval: Approval,
) {
    if !approval_applies_to_community(&approval, community) {
        return;
    }
    let entry = approvals_cache
        .entry((community.a_tag.clone(), post_id))
        .or_default();
    if !entry.iter().any(|existing| existing.event_id == approval.event_id) {
        entry.push(approval);
    }
}

/// Check if a post should be auto-approved based on author's role
///
/// Cached approvals (kind 4550) and removals (kind 4551) are relay data and
/// therefore untrusted: a decision is only honoured when its sender may
/// moderate this community and the event names this community (see
/// [`removal_applies_to_community`] / [`approval_applies_to_community`]).
pub fn compute_approval_status(post: &CommunityPost, community: &Community) -> ApprovalStatus {
    let role = get_user_role(&post.pubkey, community);
    let cache_key = (community.a_tag.clone(), post.id.clone());
    match role {
        UserRole::Owner => ApprovalStatus::AutoApproved(AutoApprovalReason::Owner),
        UserRole::Moderator => {
            // Allow the community owner to explicitly remove even a moderator's post.
            let removals = REMOVALS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(removal) = removals.get(&cache_key).filter(|removal| {
                removal_applies_to_community(removal, community)
                    && community
                        .pubkey
                        .eq_ignore_ascii_case(&removal.moderator_pubkey)
            }) {
                return ApprovalStatus::Removed(removal.clone());
            }
            ApprovalStatus::AutoApproved(AutoApprovalReason::Moderator)
        }
        UserRole::ApprovedMember => {
            // Explicit moderator removal always overrides ApprovedMember auto-approval.
            let removals = REMOVALS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(removal) = removals
                .get(&cache_key)
                .filter(|removal| removal_applies_to_community(removal, community))
            {
                return ApprovalStatus::Removed(removal.clone());
            }
            ApprovalStatus::AutoApproved(AutoApprovalReason::ApprovedMember)
        }
        UserRole::Pending | UserRole::Declined | UserRole::Visitor => {
            let removals = REMOVALS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(removal) = removals
                .get(&cache_key)
                .filter(|removal| removal_applies_to_community(removal, community))
            {
                return ApprovalStatus::Removed(removal.clone());
            }
            drop(removals);
            let approvals = APPROVALS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(post_approvals) = approvals.get(&cache_key) {
                let valid_approvals: Vec<_> = post_approvals
                    .iter()
                    .filter(|a| approval_applies_to_community(a, community))
                    .cloned()
                    .collect();
                if !valid_approvals.is_empty() {
                    return ApprovalStatus::Approved(valid_approvals);
                }
            }
            ApprovalStatus::Pending
        }
    }
}

/// Check if current user can moderate (is owner or moderator)
pub fn can_moderate(user_pubkey: &str, community: &Community) -> bool {
    matches!(
        get_user_role(user_pubkey, community),
        UserRole::Owner | UserRole::Moderator
    )
}

/// Get detailed membership status for a user in a community
/// Checks: Owner > Moderator > Member > Banned > Declined > Pending > None
pub fn get_membership_status(user_pubkey: &str, community: &Community) -> MembershipStatus {
    if community.pubkey == user_pubkey {
        return MembershipStatus::Owner;
    }
    if community.moderators.contains(&user_pubkey.to_string()) {
        return MembershipStatus::Moderator;
    }
    if dioxus_core::Runtime::try_current().is_some() {
        if let Some(members) = APPROVED_MEMBERS_CACHE.resolve().get_tracked(&community.a_tag)
            && members.contains(user_pubkey)
        {
            return MembershipStatus::Member;
        }
        if let Some(banned) = BANNED_MEMBERS_CACHE.resolve().get_tracked(&community.a_tag)
            && banned.contains(user_pubkey)
        {
            return MembershipStatus::Banned { reason: None };
        }
        if let Some(declined) = DECLINED_MEMBERS_CACHE.resolve().get_tracked(&community.a_tag)
            && declined.contains(user_pubkey)
        {
            return MembershipStatus::Declined { reason: None };
        }
        if let Some(request) = USER_PENDING_REQUESTS.resolve().get_tracked(&community.a_tag)
            && request.user_pubkey == user_pubkey
        {
            return MembershipStatus::Pending {
                request_id: request.id,
                requested_at: request.created_at,
            };
        }
    }
    MembershipStatus::None
}

/// Convert MembershipStatus to UserRole (for backward compatibility)
pub fn membership_status_to_role(status: &MembershipStatus) -> UserRole {
    match status {
        MembershipStatus::Owner => UserRole::Owner,
        MembershipStatus::Moderator => UserRole::Moderator,
        MembershipStatus::Member => UserRole::ApprovedMember,
        MembershipStatus::Pending { .. } => UserRole::Pending,
        MembershipStatus::Declined { .. } => UserRole::Declined,
        MembershipStatus::Banned { .. } => UserRole::Visitor,
        MembershipStatus::None => UserRole::Visitor,
    }
}

/// Sort communities by membership priority for display
/// Priority: Pinned > Owner > Moderator > Member > Pending > Others
pub fn sort_communities_by_membership(
    communities: Vec<Community>,
    user_pubkey: Option<&str>,
    pinned_a_tags: &HashSet<String>,
) -> Vec<CommunityWithMembership> {
    let mut result: Vec<CommunityWithMembership> = communities
        .into_iter()
        .map(|community| {
            let membership_status = user_pubkey
                .map(|pk| get_membership_status(pk, &community))
                .unwrap_or(MembershipStatus::None);
            let is_pinned = pinned_a_tags.contains(&community.a_tag);
            let pending_request_count = match &membership_status {
                MembershipStatus::Owner | MembershipStatus::Moderator => {
                    PENDING_JOIN_REQUESTS_CACHE
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&community.a_tag)
                        .map(|requests| requests.len() as u32)
                }
                _ => None,
            };
            CommunityWithMembership {
                community,
                membership_status,
                is_pinned,
                pending_request_count,
            }
        })
        .collect();
    result.sort_by(|a, b| {
        match (a.is_pinned, b.is_pinned) {
            (true, false) => return std::cmp::Ordering::Less,
            (false, true) => return std::cmp::Ordering::Greater,
            _ => {}
        }
        let priority = |status: &MembershipStatus| -> u8 {
            match status {
                MembershipStatus::Owner => 0,
                MembershipStatus::Moderator => 1,
                MembershipStatus::Member => 2,
                MembershipStatus::Pending { .. } => 3,
                MembershipStatus::Declined { .. } => 4,
                MembershipStatus::Banned { .. } => 5,
                MembershipStatus::None => 6,
            }
        };
        let a_priority = priority(&a.membership_status);
        let b_priority = priority(&b.membership_status);
        match a_priority.cmp(&b_priority) {
            std::cmp::Ordering::Equal => {
                let a_name = a.community.name.as_ref().unwrap_or(&a.community.d_tag);
                let b_name = b.community.name.as_ref().unwrap_or(&b.community.d_tag);
                a_name.to_lowercase().cmp(&b_name.to_lowercase())
            }
            other => other,
        }
    });
    result
}

/// Build filter for fetching communities (with optional limit)
pub fn communities_filter(limit: usize) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_COMMUNITY_DEFINITION))
        .limit(limit)
}

/// Build filter for a specific community by coordinate
pub fn community_by_coord_filter(pubkey: PublicKey, identifier: &str) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_COMMUNITY_DEFINITION))
        .author(pubkey)
        .identifier(identifier)
}

/// Build filter for community posts (both kind 1111 and kind 1 for backwards compat)
/// Uses uppercase A tag for NIP-22 root scope
pub fn posts_filter_by_community(
    community_a_tag: &str,
    limit: usize,
    until: Option<u64>,
) -> Filter {
    let mut filter = Filter::new()
        .kinds(vec![Kind::Comment, Kind::TextNote])
        .custom_tag(SingleLetterTag::from_char('A').unwrap(), community_a_tag)
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    filter
}

/// Build filter for legacy community posts that only carry lowercase `a` tags
/// (NIP-72 kind-1 posts and older kind-1111 posts published without uppercase `A`).
pub fn legacy_posts_filter_by_community(
    community_a_tag: &str,
    limit: usize,
    until: Option<u64>,
) -> Filter {
    let mut filter = Filter::new()
        .kinds(vec![Kind::Comment, Kind::TextNote])
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), community_a_tag)
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    filter
}

/// Build filter for top-level posts only (where k tag is "34550")
pub fn top_level_posts_filter(community_a_tag: &str, limit: usize) -> Filter {
    Filter::new()
        .kinds(vec![Kind::Comment, Kind::TextNote])
        .custom_tag(SingleLetterTag::from_char('A').unwrap(), community_a_tag)
        .custom_tag(SingleLetterTag::from_char('k').unwrap(), "34550")
        .limit(limit)
}

/// Build filter for replies to a specific post
pub fn replies_filter(parent_event_id: &str, community_a_tag: &str, limit: usize) -> Filter {
    Filter::new()
        .kinds(vec![Kind::Comment, Kind::TextNote])
        .custom_tag(SingleLetterTag::from_char('A').unwrap(), community_a_tag)
        .custom_tag(SingleLetterTag::from_char('e').unwrap(), parent_event_id)
        .limit(limit)
}

/// Build filter for approval events (kind 4550), scoped strictly to community
/// owner + moderator pubkeys so untrusted spammers cannot crowd out real
/// moderation decisions under relay limits.
pub fn approvals_filter_by_community(community: &Community, limit: usize) -> Filter {
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_APPROVAL))
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), &community.a_tag)
        .limit(limit);
    let mods = community_moderator_pubkeys(community);
    if !mods.is_empty() {
        filter = filter.authors(mods);
    }
    filter
}

/// Build filter for removal events (kind 4551), scoped strictly to community
/// owner + moderator pubkeys.
pub fn removals_filter_by_community(community: &Community) -> Filter {
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_REMOVAL))
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), &community.a_tag);
    let mods = community_moderator_pubkeys(community);
    if !mods.is_empty() {
        filter = filter.authors(mods);
    }
    filter
}

/// Build filter for approved members list (kind 34551)
pub fn approved_members_filter(community_a_tag: &str) -> Filter {
    let parts: Vec<&str> = community_a_tag.splitn(3, ':').collect();
    if parts.len() != 3 {
        return Filter::new()
            .kind(Kind::Custom(KIND_APPROVED_MEMBERS))
            .limit(0);
    }
    let pubkey = match PublicKey::from_hex(parts[1]) {
        Ok(pk) => pk,
        Err(_) => {
            return Filter::new()
                .kind(Kind::Custom(KIND_APPROVED_MEMBERS))
                .limit(0)
        }
    };
    Filter::new()
        .kind(Kind::Custom(KIND_APPROVED_MEMBERS))
        .author(pubkey)
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), community_a_tag)
        .limit(1)
}

/// Build a thread tree from flat posts list
/// Returns only top-level posts with nested replies
pub fn build_community_thread_tree(posts: Vec<CommunityPost>) -> Vec<CommunityThread> {
    let mut children_map: HashMap<Option<String>, Vec<CommunityPost>> = HashMap::new();
    for post in posts {
        children_map
            .entry(post.parent_id.clone())
            .or_default()
            .push(post);
    }
    for posts_vec in children_map.values_mut() {
        posts_vec.sort_by_key(|a| a.created_at);
    }
    fn build_tree(
        parent_id: Option<String>,
        map: &HashMap<Option<String>, Vec<CommunityPost>>,
        depth: usize,
        max_depth: usize,
    ) -> Vec<CommunityThread> {
        if depth > max_depth {
            return Vec::new();
        }
        map.get(&parent_id)
            .map(|posts| {
                posts
                    .iter()
                    .map(|post| CommunityThread {
                        post: post.clone(),
                        replies: build_tree(Some(post.id.clone()), map, depth + 1, max_depth),
                        depth,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
    let mut tree = build_tree(None, &children_map, 0, 10);
    tree.sort_by_key(|b| std::cmp::Reverse(b.post.created_at));
    tree
}

/// Flatten a thread tree back to a list (for sequential rendering with depth)
pub fn flatten_thread_tree(tree: Vec<CommunityThread>) -> Vec<(CommunityPost, usize)> {
    let mut result = Vec::new();
    fn flatten_recursive(threads: Vec<CommunityThread>, result: &mut Vec<(CommunityPost, usize)>) {
        for thread in threads {
            result.push((thread.post, thread.depth));
            flatten_recursive(thread.replies, result);
        }
    }
    flatten_recursive(tree, &mut result);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    /// Sign a `kind` event carrying `tags` with `keys` (no runtime needed).
    fn signed(kind: u16, tags: Vec<Tag>, keys: &nostr::key::Keys) -> NostrEvent {
        EventBuilder::new(Kind::Custom(kind), "")
            .tags(tags)
            .finalize(keys)
            .unwrap()
    }

    /// Community owned by `owner` whose definition `p`-tags each entry of
    /// `moderators` verbatim as a moderator.
    fn make_community(owner: &nostr::key::Keys, moderators: &[String]) -> Community {
        let mut tags = vec![Tag::identifier("test-community")];
        for moderator in moderators {
            tags.push(Tag::custom(
                "p",
                vec![moderator.clone(), "".to_string(), "moderator".to_string()],
            ));
        }
        parse_community_event(&signed(KIND_COMMUNITY_DEFINITION, tags, owner)).unwrap()
    }

    /// Kind 4550/4551 moderation event by `keys` for a fixed post, optionally
    /// naming a community in an `a` tag.
    fn moderation_event(kind: u16, keys: &nostr::key::Keys, a_tag: Option<&str>) -> NostrEvent {
        let post_id = "ab".repeat(32);
        let mut tags = vec![Tag::parse(["e", post_id.as_str()]).unwrap()];
        if let Some(a_tag) = a_tag {
            tags.push(Tag::parse(["a", a_tag]).unwrap());
        }
        signed(kind, tags, keys)
    }

    #[test]
    fn parse_moderation_events_capture_sender_and_community() {
        let keys = nostr::key::Keys::generate();
        let event = moderation_event(KIND_REMOVAL, &keys, Some("34550:abc:def"));
        let (post_id, removal) = parse_removal_event(&event).unwrap();
        assert_eq!(post_id, "ab".repeat(32));
        assert_eq!(removal.moderator_pubkey, keys.public_key().to_hex());
        assert_eq!(removal.community_a_tag.as_deref(), Some("34550:abc:def"));
        // Without an `a` tag the community binding is simply unknown.
        let (_, unbound) =
            parse_removal_event(&moderation_event(KIND_REMOVAL, &keys, None)).unwrap();
        assert_eq!(unbound.community_a_tag, None);
        // Approvals carry the same binding.
        let event = moderation_event(KIND_APPROVAL, &keys, Some("34550:abc:def"));
        let (post_id, approval) = parse_approval_event(&event).unwrap();
        assert_eq!(post_id, "ab".repeat(32));
        assert_eq!(approval.moderator_pubkey, keys.public_key().to_hex());
        assert_eq!(approval.community_a_tag.as_deref(), Some("34550:abc:def"));
    }

    #[test]
    fn is_community_moderator_accepts_owner_and_listed_moderators_only() {
        let owner = nostr::key::Keys::generate();
        let moderator = nostr::key::Keys::generate();
        let community = make_community(&owner, &[moderator.public_key().to_hex()]);
        assert!(is_community_moderator(&owner.public_key().to_hex(), &community));
        assert!(is_community_moderator(
            &moderator.public_key().to_hex(),
            &community
        ));
        // Moderator entries are stored verbatim: an uppercase `p` tag still matches.
        let upper = make_community(&owner, &[moderator.public_key().to_hex().to_uppercase()]);
        assert!(is_community_moderator(
            &moderator.public_key().to_hex(),
            &upper
        ));
        // A random pubkey is neither owner nor moderator.
        let random = nostr::key::Keys::generate();
        assert!(!is_community_moderator(&random.public_key().to_hex(), &community));
        assert!(!is_community_moderator(&random.public_key().to_hex(), &upper));
    }

    #[test]
    fn forged_removal_is_ignored() {
        let owner = nostr::key::Keys::generate();
        let community = make_community(&owner, &[]);
        // Anyone can publish a kind 4551 naming this community's post…
        let attacker = nostr::key::Keys::generate();
        let event = moderation_event(KIND_REMOVAL, &attacker, Some(&community.a_tag));
        let (_, forged) = parse_removal_event(&event).unwrap();
        assert!(!removal_applies_to_community(&forged, &community));
        // …but only the owner's (or a moderator's) removal hides the post.
        let event = moderation_event(KIND_REMOVAL, &owner, Some(&community.a_tag));
        let (_, legit) = parse_removal_event(&event).unwrap();
        assert!(removal_applies_to_community(&legit, &community));
    }

    #[test]
    fn removal_from_another_community_is_ignored() {
        let owner = nostr::key::Keys::generate();
        let viewed = make_community(&owner, &[]);
        let other = "34550:0000000000000000000000000000000000000000000000000000000000000000:other";
        // Legitimate sender, but the removal was issued in a different
        // community: a cross-posted post must stay visible here.
        let event = moderation_event(KIND_REMOVAL, &owner, Some(other));
        let (_, foreign) = parse_removal_event(&event).unwrap();
        assert!(!removal_applies_to_community(&foreign, &viewed));
        let event = moderation_event(KIND_REMOVAL, &owner, Some(&viewed.a_tag));
        let (_, own) = parse_removal_event(&event).unwrap();
        assert!(removal_applies_to_community(&own, &viewed));
        // Approvals are bound the same way.
        let event = moderation_event(KIND_APPROVAL, &owner, Some(other));
        let (_, foreign) = parse_approval_event(&event).unwrap();
        assert!(!approval_applies_to_community(&foreign, &viewed));
        let event = moderation_event(KIND_APPROVAL, &owner, Some(&viewed.a_tag));
        let (_, own) = parse_approval_event(&event).unwrap();
        assert!(approval_applies_to_community(&own, &viewed));
    }

    #[test]
    fn unbound_moderation_events_are_rejected() {
        let owner = nostr::key::Keys::generate();
        let viewed = make_community(&owner, &[]);
        let stranger = nostr::key::Keys::generate();
        // Per NIP-72, moderation events without an `a` tag binding them to this
        // community must be rejected even if authored by the owner.
        let event = moderation_event(KIND_REMOVAL, &owner, None);
        let (_, unbound) = parse_removal_event(&event).unwrap();
        assert!(!removal_applies_to_community(&unbound, &viewed));
        let event = moderation_event(KIND_APPROVAL, &owner, None);
        let (_, unbound_app) = parse_approval_event(&event).unwrap();
        assert!(!approval_applies_to_community(&unbound_app, &viewed));
        // Stranger without `a` tag is also rejected.
        let event = moderation_event(KIND_REMOVAL, &stranger, None);
        let (_, forged) = parse_removal_event(&event).unwrap();
        assert!(!removal_applies_to_community(&forged, &viewed));
    }

    #[test]
    fn forged_removal_cannot_overwrite_moderator_removal_and_cache_is_community_scoped() {
        let owner = nostr::key::Keys::generate();
        let attacker = nostr::key::Keys::generate();
        let comm_a = make_community(&owner, &[]);
        let mut comm_b = make_community(&owner, &[]);
        comm_b.d_tag = "other".to_string();
        comm_b.a_tag = format!("34550:{}:other", owner.public_key().to_hex());

        let mut cache = HashMap::new();
        let legit_ev = moderation_event(KIND_REMOVAL, &owner, Some(&comm_a.a_tag));
        let (post_id, legit) = parse_removal_event(&legit_ev).unwrap();
        cache_validated_removal(&mut cache, &comm_a, post_id.clone(), legit.clone());

        // Forged removal from attacker must not overwrite the legitimate entry.
        let forged_ev = moderation_event(KIND_REMOVAL, &attacker, Some(&comm_a.a_tag));
        let (_, forged) = parse_removal_event(&forged_ev).unwrap();
        cache_validated_removal(&mut cache, &comm_a, post_id.clone(), forged);

        let stored = cache.get(&(comm_a.a_tag.clone(), post_id.clone())).unwrap();
        assert_eq!(stored.event_id, legit.event_id);
        // Cross-community isolation: comm_b has no removal for the same post_id.
        assert!(!cache.contains_key(&(comm_b.a_tag.clone(), post_id)));
    }

    #[test]
    fn member_list_pubkeys_normalises_and_drops_invalid_entries() {
        let owner = nostr::key::Keys::generate();
        let alice = nostr::key::Keys::generate();
        let bob = nostr::key::Keys::generate();
        let alice_hex = alice.public_key().to_hex();
        let bob_hex = bob.public_key().to_hex().to_uppercase();
        let event = signed(
            KIND_APPROVED_MEMBERS,
            vec![
                Tag::parse(["a", "34550:x:y"]).unwrap(),
                Tag::parse(["p", alice_hex.as_str()]).unwrap(),
                Tag::parse(["p", bob_hex.as_str()]).unwrap(),
                Tag::parse(["p", "not-a-pubkey"]).unwrap(),
            ],
            &owner,
        );
        let mut members = member_list_pubkeys(&event);
        members.sort();
        let mut expected = vec![alice.public_key().to_hex(), bob.public_key().to_hex()];
        expected.sort();
        assert_eq!(members, expected);
    }

    #[test]
    fn newest_members_list_event_picks_newest_owner_event() {
        let owner = nostr::key::Keys::generate();
        let stranger = nostr::key::Keys::generate();
        let list = |keys: &nostr::key::Keys, at: u64| {
            EventBuilder::new(Kind::Custom(KIND_APPROVED_MEMBERS), "")
                .custom_created_at(Timestamp::from(at))
                .finalize(keys)
                .unwrap()
        };
        let older = list(&owner, 1_000);
        let newer = list(&owner, 2_000);
        let foreign = list(&stranger, 3_000);
        // Newest owner-authored event wins, whatever the order.
        let picked = newest_members_list_event(
            vec![older.clone(), foreign.clone(), newer.clone()],
            owner.public_key(),
        );
        assert_eq!(picked.map(|event| event.id), Some(newer.id));
        // A newer list by someone else is never a base.
        let picked = newest_members_list_event(
            vec![older.clone(), foreign.clone()],
            owner.public_key(),
        );
        assert_eq!(picked.map(|event| event.id), Some(older.id));
        // Only foreign events, or nothing at all: None.
        assert!(newest_members_list_event(vec![foreign], owner.public_key()).is_none());
        assert!(newest_members_list_event(vec![], owner.public_key()).is_none());
    }
}
