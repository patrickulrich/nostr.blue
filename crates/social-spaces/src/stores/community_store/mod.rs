//! Community Store
//! Handles NIP-72 Moderated Communities + Extended Community Protocol
//!
//! Supported Event Kinds:
//! - `34550`: Community definition (addressable)
//! - `34551`: Approved members list **and** NIP-9B structured rules (safely discriminated)
//! - `34552`: Declined members list
//! - `34553`: Banned members list
//! - `34554`: Pinned posts list
//! - `34555`: Pinned groups list (read-side interop)
//! - `4550`: Moderator post approval (with verified embedded event JSON recovery)
//! - `4551`: Moderator post removal
//! - `4552`: Join request
//! - `4553`: Leave request
//! - `4554`: Close report resolution
//! - `1984`: Community-scoped NIP-56 report
//! - `1111`, `1`, `11`, `6`, `16`, `20`, `21`, `22`, `30023`, `1068`: Community posts & replies

use nostrblue_protocol::CompactSortExt;
mod fetch;
mod publish;

pub use fetch::*;
pub use publish::*;

use crate::stores::entity_store::{EntityMap, EntityStoreExt, GlobalEntityStore};
use crate::utils::format::truncate_pubkey;
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
pub use nostrblue_protocol::nips::nip72::{
    coordinates_match, normalize_coordinate, validate_draft_against_rules, CommunityCloseReport,
    CommunityDefinitionParams, CommunityRelay, CommunityRelayMarker, CommunityReport,
    CommunityStructuredRules, Kind34551Payload, PinnedGroupRef, KIND_APPROVAL,
    KIND_APPROVED_MEMBERS, KIND_BANNED_MEMBERS, KIND_CLOSE_REPORT, KIND_COMMUNITY_DEFINITION,
    KIND_COMMUNITY_POST, KIND_DECLINED_MEMBERS, KIND_JOIN_REQUEST, KIND_LEAVE_REQUEST,
    KIND_PINNED_GROUPS, KIND_PINNED_POSTS, KIND_REMOVAL, KIND_REPORT,
    SUPPORTED_COMMUNITY_POST_KINDS,
};
use nostrblue_protocol::nips::nip72;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

const COMMUNITY_CACHE_SIZE: usize = 200;
const POST_CACHE_SIZE: usize = 1000;
const MEMBERSHIP_CACHE_SIZE: usize = 200;

#[derive(Clone, Debug, PartialEq)]
pub struct Community {
    pub id: String,
    pub pubkey: String,
    pub d_tag: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub image: Option<String>,
    pub image_dims: Option<(u32, u32)>,
    pub banner: Option<String>,
    pub rules: Option<String>,
    pub categories: Vec<String>,
    pub moderators: Vec<String>,
    pub relays: Vec<CommunityRelay>,
    pub a_tag: String,
    pub naddr: String,
    pub created_at: u64,
    pub event: NostrEvent,
}

impl Community {
    pub fn display_name(&self) -> &str {
        self.name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.d_tag)
    }

    pub fn relays_for(&self, marker: Option<CommunityRelayMarker>) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for relay in &self.relays {
            let matches = match (marker, relay.marker) {
                (None, _) => true,
                (Some(want), Some(have)) => want == have,
                (Some(_), None) => true,
            };
            if matches && seen.insert(relay.url.to_ascii_lowercase()) {
                out.push(relay.url.clone());
            }
        }
        out
    }

    pub fn all_relay_urls(&self) -> Vec<String> {
        self.relays_for(None)
    }

    pub fn primary_relay_hint(&self, marker: Option<CommunityRelayMarker>) -> Option<String> {
        self.relays_for(marker).into_iter().next()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommunityPost {
    pub id: String,
    pub pubkey: String,
    pub content: String,
    pub title: Option<String>,
    pub community_a_tag: String,
    pub parent_id: Option<String>,
    pub parent_pubkey: Option<String>,
    pub kind: u16,
    pub created_at: u64,
    pub event: NostrEvent,
    pub approval_status: ApprovalStatus,
    pub is_top_level: bool,
}

/// Paginated response from [`fetch_community_posts_page`], preserving the raw
/// pre-filter pagination cursor so unapproved/removed items never stall scrolling.
#[derive(Clone, Debug)]
pub struct CommunityPostsPage {
    pub posts: Vec<CommunityPost>,
    pub raw_count: usize,
    pub oldest_raw_ts: Option<u64>,
    pub has_more: bool,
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
#[derive(Clone, Debug, PartialEq)]
pub struct CommunityThread {
    pub post: CommunityPost,
    pub replies: Vec<CommunityThread>,
    pub depth: usize,
}

/// Community definitions cache (keyed by a_tag)
pub static COMMUNITIES_CACHE: LazyLock<Mutex<LruCache<String, Community>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(COMMUNITY_CACHE_SIZE).unwrap())));

/// Posts cache (keyed by event_id)
pub static POSTS_CACHE: LazyLock<Mutex<LruCache<String, CommunityPost>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(POST_CACHE_SIZE).unwrap())));

type CommunityPostKey = (String, String);

const APPROVALS_CACHE_SIZE: usize = 2_000;
const REMOVALS_CACHE_SIZE: usize = 2_000;
const DELETED_APPROVALS_CACHE_SIZE: usize = 4_000;
const MODERATION_LOADED_CACHE_SIZE: usize = 256;

/// Bounded approvals cache (keyed by `(community_a_tag, post_event_id)` -> deduplicated `Vec<Approval>`)
pub static APPROVALS_CACHE: LazyLock<Mutex<LruCache<CommunityPostKey, Vec<Approval>>>> =
    LazyLock::new(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(APPROVALS_CACHE_SIZE).unwrap(),
        ))
    });

/// Bounded removals cache (keyed by `(community_a_tag, post_event_id)` -> newest valid `Removal`)
pub static REMOVALS_CACHE: LazyLock<Mutex<LruCache<CommunityPostKey, Removal>>> =
    LazyLock::new(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(REMOVALS_CACHE_SIZE).unwrap(),
        ))
    });

/// Moderator-authored NIP-09 `kind 5` deletions of `4550` approval events, keyed strictly by
/// `(approval_event_id_lower, deleting_pubkey_lower)` so Moderator B cannot forge deletions of
/// Moderator A's approvals.
pub static DELETED_APPROVALS_CACHE: LazyLock<Mutex<LruCache<(String, String), ()>>> =
    LazyLock::new(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(DELETED_APPROVALS_CACHE_SIZE).unwrap(),
        ))
    });

/// Bounded last moderation-fetch epoch seconds per community `a_tag`.
pub(super) static MODERATION_LOADED_AT: LazyLock<Mutex<LruCache<String, u64>>> =
    LazyLock::new(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(MODERATION_LOADED_CACHE_SIZE).unwrap(),
        ))
    });

/// Approved members by community (a_tag -> Set of lowercase hex pubkeys, O(1) per-community reactive)
pub static APPROVED_MEMBERS_CACHE: GlobalEntityStore<String, HashSet<String>> =
    Global::new(|| EntityMap::new(MEMBERSHIP_CACHE_SIZE));

/// Pending join requests by community (a_tag -> Vec<JoinRequest>, O(1) per-community reactive)
pub static PENDING_JOIN_REQUESTS_CACHE: GlobalEntityStore<String, Vec<JoinRequest>> =
    Global::new(|| EntityMap::new(MEMBERSHIP_CACHE_SIZE));

/// User's own pending join requests (a_tag -> JoinRequest, O(1) per-community reactive)
pub static USER_PENDING_REQUESTS: GlobalEntityStore<String, JoinRequest> =
    Global::new(|| EntityMap::new(MEMBERSHIP_CACHE_SIZE));

/// Declined members by community (a_tag -> Set of lowercase hex pubkeys, O(1) per-community reactive)
pub static DECLINED_MEMBERS_CACHE: GlobalEntityStore<String, HashSet<String>> =
    Global::new(|| EntityMap::new(MEMBERSHIP_CACHE_SIZE));

/// Banned members by community (a_tag -> Set of lowercase hex pubkeys, O(1) per-community reactive)
pub static BANNED_MEMBERS_CACHE: GlobalEntityStore<String, HashSet<String>> =
    Global::new(|| EntityMap::new(MEMBERSHIP_CACHE_SIZE));

/// Pinned post IDs by community (a_tag -> ordered Vec of event IDs from kind 34554)
pub static PINNED_POSTS_CACHE: GlobalEntityStore<String, Vec<String>> =
    Global::new(|| EntityMap::new(MEMBERSHIP_CACHE_SIZE));

/// Optional NIP-9B structured rules parsed from rule-bearing kind 34551 events (a_tag -> rules)
pub static COMMUNITY_RULES_CACHE: GlobalEntityStore<String, CommunityStructuredRules> =
    Global::new(|| EntityMap::new(MEMBERSHIP_CACHE_SIZE));

/// Community NIP-56 reports (`1984`) with `4554` close-report resolutions (a_tag -> Vec<CommunityReport>)
pub static COMMUNITY_REPORTS_CACHE: GlobalEntityStore<String, Vec<CommunityReport>> =
    Global::new(|| EntityMap::new(MEMBERSHIP_CACHE_SIZE));

/// Reset account-scoped and moderation community state (logout / account switch).
pub fn reset_account_state() {
    APPROVALS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    REMOVALS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    DELETED_APPROVALS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    MODERATION_LOADED_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    if dioxus::core::Runtime::try_current().is_some() {
        USER_PENDING_REQUESTS.resolve().clear_entries();
        APPROVED_MEMBERS_CACHE.resolve().clear_entries();
        DECLINED_MEMBERS_CACHE.resolve().clear_entries();
        BANNED_MEMBERS_CACHE.resolve().clear_entries();
        PENDING_JOIN_REQUESTS_CACHE.resolve().clear_entries();
        PINNED_POSTS_CACHE.resolve().clear_entries();
        COMMUNITY_RULES_CACHE.resolve().clear_entries();
        COMMUNITY_REPORTS_CACHE.resolve().clear_entries();
    }
}

/// Get a community from cache by a_tag
pub fn get_cached_community(a_tag: &str) -> Option<Community> {
    let key = normalize_coordinate(a_tag).unwrap_or_else(|| a_tag.to_string());
    COMMUNITIES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(&key)
        .cloned()
}

/// Get a community from cache by naddr
pub fn get_cached_community_by_naddr(naddr: &str) -> Option<Community> {
    let parsed_coord = crate::utils::nips::nip19::parse_naddr(naddr)
        .ok()
        .map(|c| format!("{}:{}:{}", c.kind, c.pubkey, c.identifier));
    let cache = COMMUNITIES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(ref coord) = parsed_coord
        && let Some(comm) = cache.peek(coord)
    {
        return Some(comm.clone());
    }
    cache
        .iter()
        .find(|(_, comm)| comm.naddr == naddr)
        .map(|(_, comm)| comm.clone())
}

/// Cache a community (only replaces if newer or equal `created_at`)
pub fn cache_community(community: Community) {
    let mut cache = COMMUNITIES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let replace = cache
        .peek(&community.a_tag)
        .is_none_or(|prev| community.created_at >= prev.created_at);
    if replace {
        cache.put(community.a_tag.clone(), community);
    }
}

/// Cache multiple communities
pub fn cache_communities(communities: &[Community]) {
    let mut cache = COMMUNITIES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    for community in communities {
        let replace = cache
            .peek(&community.a_tag)
            .is_none_or(|prev| community.created_at >= prev.created_at);
        if replace {
            cache.put(community.a_tag.clone(), community.clone());
        }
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

/// Parse community definition (kind 34550) via pure [`nip72::parse_community_definition`].
pub fn parse_community_event(event: &NostrEvent) -> Option<Community> {
    let def = nip72::parse_community_definition(event)?;
    Some(Community {
        id: def.id,
        pubkey: def.pubkey,
        d_tag: def.d_tag,
        name: def.name,
        description: def.description,
        image: def.image,
        image_dims: def.image_dims,
        banner: def.banner,
        rules: def.rules,
        categories: def.categories,
        moderators: def.moderators,
        relays: def.relays,
        a_tag: def.a_tag,
        naddr: def.naddr,
        created_at: def.created_at,
        event: def.event,
    })
}

/// Parse community post across all supported NIP-72/NIP-22/NIP-10 kinds.
pub fn parse_community_post(event: &NostrEvent, community_a_tag: &str) -> Option<CommunityPost> {
    let parsed = nip72::parse_community_post(event, community_a_tag)?;
    Some(CommunityPost {
        id: parsed.id,
        pubkey: parsed.pubkey,
        content: parsed.content,
        title: parsed.title,
        community_a_tag: parsed.community_a_tag,
        parent_id: parsed.parent_id,
        parent_pubkey: parsed.parent_pubkey,
        kind: parsed.kind,
        created_at: parsed.created_at,
        event: parsed.event,
        approval_status: ApprovalStatus::Pending,
        is_top_level: parsed.is_top_level,
    })
}

/// Normalize a non-`34550:*` addressable/replaceable post target coordinate
/// (`<kind>:<64-hex-pubkey>:<d>`), lowercasing the hex pubkey component.
pub fn normalize_target_coordinate(coord: &str) -> Option<String> {
    let mut parts = coord.trim().splitn(3, ':');
    let kind_str = parts.next()?;
    let pk_str = parts.next()?;
    let d_tag = parts.next()?;
    let kind_num: u16 = kind_str.parse().ok()?;
    if kind_num == KIND_COMMUNITY_DEFINITION {
        return None;
    }
    let pk = PublicKey::from_hex(pk_str).ok()?;
    Some(format!("{}:{}:{}", kind_num, pk.to_hex(), d_tag))
}

/// Compute the canonical addressable/replaceable target coordinate for a post
/// event (e.g. `30023:<pubkey>:<d>` for long-form articles), if applicable.
pub fn post_target_coordinate(event: &NostrEvent) -> Option<String> {
    if event.kind.is_addressable() {
        let d_tag = event.tags.identifier()?;
        Some(format!(
            "{}:{}:{}",
            event.kind.as_u16(),
            event.pubkey.to_hex(),
            d_tag
        ))
    } else if event.kind.is_replaceable() {
        Some(format!("{}:{}:", event.kind.as_u16(), event.pubkey.to_hex()))
    } else {
        None
    }
}

fn first_community_a_tag(tags: &Tags) -> Option<String> {
    let mut fallback: Option<String> = None;
    for tag in tags.iter() {
        let s = tag.as_slice();
        if s.first().map(|v| v.as_str()) == Some("a")
            && let Some(raw) = s.get(1).map(|v| v.trim()).filter(|v| !v.is_empty())
        {
            if let Some(norm) = normalize_coordinate(raw) {
                return Some(norm);
            }
            if fallback.is_none() {
                fallback = Some(raw.to_string());
            }
        }
    }
    fallback
}

/// Parse approval event (kind 4550)
pub fn parse_approval_event(event: &NostrEvent) -> Option<(String, Approval)> {
    let parsed = nip72::parse_approval(event)?;
    let post_id = EventId::from_hex(parsed.post_id.trim())
        .ok()
        .map(|id| id.to_hex())
        .unwrap_or_else(|| parsed.post_id.to_ascii_lowercase());
    let community_a_tag = first_community_a_tag(&event.tags).or(parsed.community_a_tag);
    Some((
        post_id,
        Approval {
            event_id: parsed.event_id,
            moderator_pubkey: parsed.moderator_pubkey,
            approved_at: parsed.approved_at,
            community_a_tag,
        },
    ))
}

/// Parse removal event (kind 4551)
pub fn parse_removal_event(event: &NostrEvent) -> Option<(String, Removal)> {
    let parsed = nip72::parse_removal(event)?;
    let post_id = EventId::from_hex(parsed.post_id.trim())
        .ok()
        .map(|id| id.to_hex())
        .unwrap_or_else(|| parsed.post_id.to_ascii_lowercase());
    let community_a_tag = first_community_a_tag(&event.tags).or(parsed.community_a_tag);
    Some((
        post_id,
        Removal {
            event_id: parsed.event_id,
            moderator_pubkey: parsed.moderator_pubkey,
            removed_at: parsed.removed_at,
            reason: parsed.reason,
            community_a_tag,
        },
    ))
}

/// Parse and validate a kind `4550` approval event specifically for `community`.
///
/// Supports multi-community `a` tags, non-`34550:*` addressable/replaceable post
/// targets (`a` tags like `30023:<pk>:<d>`), and strict embedded `.content`
/// verification (Schnorr signature + event ID + `p` author + `k` kind + coordinate).
pub fn parse_approval_for_community(
    event: &NostrEvent,
    community: &Community,
) -> Option<(Vec<String>, Approval, Option<NostrEvent>)> {
    if event.kind.as_u16() != KIND_APPROVAL {
        return None;
    }
    let mod_pk = event.pubkey.to_hex();
    if !is_community_moderator(&mod_pk, community) {
        return None;
    }

    let mut targets_this_community = false;
    let mut target_coords: Vec<String> = Vec::new();
    let mut e_post_id: Option<String> = None;
    let mut p_author_hex: Option<String> = None;
    let mut k_kind: Option<u16> = None;

    for tag in event.tags.iter() {
        let s = tag.as_slice();
        let Some(name) = s.first().map(|v| v.as_str()) else {
            continue;
        };
        let Some(raw) = s.get(1).map(|v| v.trim()).filter(|v| !v.is_empty()) else {
            continue;
        };
        match name {
            "a" => {
                if coordinates_match(raw, &community.a_tag) {
                    targets_this_community = true;
                } else if let Some(coord) = normalize_target_coordinate(raw)
                    && !target_coords.contains(&coord)
                {
                    target_coords.push(coord);
                }
            }
            "e" if e_post_id.is_none() => {
                if let Ok(eid) = EventId::from_hex(raw) {
                    e_post_id = Some(eid.to_hex());
                }
            }
            "p" if p_author_hex.is_none() => {
                if let Ok(pk) = PublicKey::from_hex(raw) {
                    p_author_hex = Some(pk.to_hex());
                }
            }
            "k" if k_kind.is_none() => {
                if let Ok(k) = raw.parse::<u16>() {
                    k_kind = Some(k);
                }
            }
            _ => {}
        }
    }

    if !targets_this_community {
        return None;
    }

    let embedded_event = if !event.content.trim().is_empty() {
        serde_json::from_str::<NostrEvent>(event.content.trim())
            .ok()
            .filter(|embedded| {
                if embedded.verify().is_err() {
                    return false;
                }
                if let Some(ref expected_id) = e_post_id
                    && !embedded.id.to_hex().eq_ignore_ascii_case(expected_id)
                {
                    return false;
                }
                if let Some(ref expected_pk) = p_author_hex
                    && !embedded.pubkey.to_hex().eq_ignore_ascii_case(expected_pk)
                {
                    return false;
                }
                if let Some(expected_k) = k_kind
                    && embedded.kind.as_u16() != expected_k
                {
                    return false;
                }
                if !target_coords.is_empty() {
                    let Some(emb_coord) = post_target_coordinate(embedded) else {
                        return false;
                    };
                    if !target_coords.iter().any(|c| c == &emb_coord) {
                        return false;
                    }
                }
                true
            })
    } else {
        None
    };

    let mut target_keys: Vec<String> = Vec::new();
    if let Some(pid) = e_post_id {
        target_keys.push(pid);
    } else if let Some(ref emb) = embedded_event {
        target_keys.push(emb.id.to_hex());
    }
    for coord in target_coords {
        if !target_keys.contains(&coord) {
            target_keys.push(coord);
        }
    }
    if target_keys.is_empty() {
        return None;
    }

    let approval = Approval {
        event_id: event.id.to_hex(),
        moderator_pubkey: mod_pk,
        approved_at: event.created_at.as_secs(),
        community_a_tag: Some(community.a_tag.clone()),
    };
    Some((target_keys, approval, embedded_event))
}

/// Parse and validate a kind `4551` removal event specifically for `community`.
///
/// Supports multi-community `a` tags and non-`34550:*` addressable/replaceable targets.
pub fn parse_removal_for_community(
    event: &NostrEvent,
    community: &Community,
) -> Option<(Vec<String>, Removal)> {
    if event.kind.as_u16() != KIND_REMOVAL {
        return None;
    }
    let mod_pk = event.pubkey.to_hex();
    if !is_community_moderator(&mod_pk, community) {
        return None;
    }

    let mut targets_this_community = false;
    let mut target_coords: Vec<String> = Vec::new();
    let mut e_post_id: Option<String> = None;

    for tag in event.tags.iter() {
        let s = tag.as_slice();
        let Some(name) = s.first().map(|v| v.as_str()) else {
            continue;
        };
        let Some(raw) = s.get(1).map(|v| v.trim()).filter(|v| !v.is_empty()) else {
            continue;
        };
        match name {
            "a" => {
                if coordinates_match(raw, &community.a_tag) {
                    targets_this_community = true;
                } else if let Some(coord) = normalize_target_coordinate(raw)
                    && !target_coords.contains(&coord)
                {
                    target_coords.push(coord);
                }
            }
            "e" if e_post_id.is_none() => {
                if let Ok(eid) = EventId::from_hex(raw) {
                    e_post_id = Some(eid.to_hex());
                }
            }
            _ => {}
        }
    }

    if !targets_this_community {
        return None;
    }

    let mut target_keys: Vec<String> = Vec::new();
    if let Some(pid) = e_post_id {
        target_keys.push(pid);
    }
    for coord in target_coords {
        if !target_keys.contains(&coord) {
            target_keys.push(coord);
        }
    }
    if target_keys.is_empty() {
        return None;
    }

    let reason = {
        let trimmed = event.content.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    };
    let removal = Removal {
        event_id: event.id.to_hex(),
        moderator_pubkey: mod_pk,
        removed_at: event.created_at.as_secs(),
        reason,
        community_a_tag: Some(community.a_tag.clone()),
    };
    Some((target_keys, removal))
}

/// Whether `moderator_pubkey` may moderate `community`: its owner or one of
/// the moderators `p`-tagged in the definition event (case-insensitive).
pub fn is_community_moderator(moderator_pubkey: &str, community: &Community) -> bool {
    !moderator_pubkey.is_empty()
        && (community.pubkey.eq_ignore_ascii_case(moderator_pubkey)
            || community
                .moderators
                .iter()
                .any(|m| m.eq_ignore_ascii_case(moderator_pubkey)))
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

/// Whether a moderation event (kind 4550/4551/4554) is bound to `community`.
pub fn moderation_event_targets_community(
    issued_in: Option<&str>,
    community: &Community,
) -> bool {
    matches!(issued_in, Some(a_tag) if coordinates_match(a_tag, &community.a_tag))
}

/// Whether a cached removal may hide a post in `community`.
pub fn removal_applies_to_community(removal: &Removal, community: &Community) -> bool {
    is_community_moderator(&removal.moderator_pubkey, community)
        && moderation_event_targets_community(removal.community_a_tag.as_deref(), community)
}

/// Whether a cached approval counts in `community`.
pub fn approval_applies_to_community(approval: &Approval, community: &Community) -> bool {
    is_community_moderator(&approval.moderator_pubkey, community)
        && moderation_event_targets_community(approval.community_a_tag.as_deref(), community)
}

/// `p`-tag pubkeys of a NIP-72 members-list event (kinds 34551/34552/34553),
/// normalised to lowercase hex. Entries that are not valid hex pubkeys are dropped.
pub fn member_list_pubkeys(event: &NostrEvent) -> Vec<String> {
    nip72::extract_member_pubkeys(event)
}

/// The newest owner-authored members-list event in a relay response.
#[cfg(test)]
pub fn newest_members_list_event(
    events: Vec<NostrEvent>,
    owner: PublicKey,
) -> Option<NostrEvent> {
    events
        .into_iter()
        .filter(|event| event.pubkey == owner)
        .max_by_key(|event| event.created_at)
}

/// Verify that an addressable community list (`34551`/`34552`/`34553`/`34554`)
/// is explicitly bound to `community` (preventing cross-community poisoning when
/// one moderator oversees multiple communities sharing the same `d` tag).
pub fn community_list_targets_community(ev: &NostrEvent, community: &Community) -> bool {
    let mut saw_a_tag = false;
    for tag in ev.tags.iter() {
        if tag.kind() == "a"
            && let Some(val) = tag.content()
        {
            saw_a_tag = true;
            if coordinates_match(val, &community.a_tag) {
                return true;
            }
        }
    }
    if saw_a_tag {
        return false;
    }
    // Legacy lists without an explicit `a` tag: require either `d == community.a_tag`,
    // or owner authorship with `d == community.d_tag`.
    let Some(d_tag) = ev.tags.identifier() else {
        return false;
    };
    coordinates_match(&d_tag, &community.a_tag)
        || (ev.pubkey.to_hex().eq_ignore_ascii_case(&community.pubkey) && d_tag == community.d_tag)
}

/// The newest moderator-or-owner-authored list event (`34551`/`34552`/`34553`/`34554`)
/// strictly bound to `community`.
pub fn newest_community_list_event(
    events: Vec<NostrEvent>,
    community: &Community,
) -> Option<NostrEvent> {
    events
        .into_iter()
        .filter(|ev| {
            is_community_moderator(&ev.pubkey.to_hex(), community)
                && community_list_targets_community(ev, community)
        })
        .max_by_key(|ev| ev.created_at)
}

/// Parse join request event (kind 4552)
pub fn parse_join_request(event: &NostrEvent) -> Option<JoinRequest> {
    let parsed = nip72::parse_join_request(event)?;
    Some(JoinRequest {
        id: parsed.id,
        community_a_tag: parsed.community_a_tag,
        user_pubkey: parsed.user_pubkey,
        reason: parsed.reason,
        created_at: parsed.created_at,
        event: Some(parsed.event),
    })
}

/// Determine user's role in a community (case-insensitive; banned members are never ApprovedMember).
pub fn get_user_role(user_pubkey: &str, community: &Community) -> UserRole {
    let pk_lower = user_pubkey.to_ascii_lowercase();
    if community.pubkey.eq_ignore_ascii_case(&pk_lower) {
        return UserRole::Owner;
    }
    if community
        .moderators
        .iter()
        .any(|m| m.eq_ignore_ascii_case(&pk_lower))
    {
        return UserRole::Moderator;
    }
    if dioxus::core::Runtime::try_current().is_some() {
        if let Some(banned) = BANNED_MEMBERS_CACHE.resolve().get_tracked(&community.a_tag)
            && banned.contains(&pk_lower)
        {
            return UserRole::Visitor;
        }
        if let Some(members) = APPROVED_MEMBERS_CACHE.resolve().get_tracked(&community.a_tag)
            && members.contains(&pk_lower)
        {
            return UserRole::ApprovedMember;
        }
    }
    UserRole::Visitor
}

/// Cache a validated NIP-72 removal for `(community.a_tag, post_id)`.
pub(super) fn cache_validated_removal(
    removals_cache: &mut LruCache<(String, String), Removal>,
    community: &Community,
    post_id: String,
    removal: Removal,
) {
    if !removal_applies_to_community(&removal, community) {
        return;
    }
    let key = (community.a_tag.clone(), post_id);
    let replace = removals_cache.peek(&key).is_none_or(|cur| {
        removal.removed_at > cur.removed_at
            || (removal.removed_at == cur.removed_at && removal.event_id < cur.event_id)
    });
    if replace {
        removals_cache.put(key, removal);
    }
}

/// Cache a validated NIP-72 approval for `(community.a_tag, post_id)`,
/// deduplicating by `approval.event_id`.
pub(super) fn cache_validated_approval(
    approvals_cache: &mut LruCache<(String, String), Vec<Approval>>,
    community: &Community,
    post_id: String,
    approval: Approval,
) {
    if !approval_applies_to_community(&approval, community) {
        return;
    }
    let key = (community.a_tag.clone(), post_id);
    if let Some(entry) = approvals_cache.get_mut(&key) {
        if !entry.iter().any(|existing| existing.event_id == approval.event_id) {
            entry.push(approval);
        }
    } else {
        approvals_cache.put(key, vec![approval]);
    }
}

/// Reconcile valid non-deleted `4550` approvals against the newest valid `4551`
/// removal for a post by moderator timestamp.
///
/// The newest moderator action wins; ties fail closed in favor of removal.
pub fn reconcile_moderation_actions(
    valid_approvals: Vec<Approval>,
    newest_removal: Option<Removal>,
) -> Option<ApprovalStatus> {
    let newest_approval_ts = valid_approvals.iter().map(|a| a.approved_at).max();
    match (newest_approval_ts, newest_removal) {
        (Some(app_ts), Some(rem)) => {
            if app_ts > rem.removed_at {
                Some(ApprovalStatus::Approved(valid_approvals))
            } else {
                Some(ApprovalStatus::Removed(rem))
            }
        }
        (Some(_), None) => Some(ApprovalStatus::Approved(valid_approvals)),
        (None, Some(rem)) => Some(ApprovalStatus::Removed(rem)),
        (None, None) => None,
    }
}

/// Compute effective approval status for a post in `community`.
///
/// Enforces moderator authenticity, community binding, ban lists (`34553`),
/// addressable/replaceable post coordinates, newest-timestamp reconciliation
/// between `4551` removals and `4550` approvals, and NIP-09 `kind 5` approval deletions.
pub fn compute_approval_status(post: &CommunityPost, community: &Community) -> ApprovalStatus {
    let pk_lower = post.pubkey.to_ascii_lowercase();
    let role = get_user_role(&pk_lower, community);

    // Banned non-moderator authors are never auto-approved and are hidden from approved feeds.
    if !matches!(role, UserRole::Owner | UserRole::Moderator)
        && dioxus::core::Runtime::try_current().is_some()
        && BANNED_MEMBERS_CACHE
            .resolve()
            .get_tracked(&community.a_tag)
            .is_some_and(|banned| banned.contains(&pk_lower))
    {
        return ApprovalStatus::Removed(Removal {
            event_id: String::new(),
            moderator_pubkey: community.pubkey.clone(),
            removed_at: 0,
            reason: Some("Author is banned from this community".to_string()),
            community_a_tag: Some(community.a_tag.clone()),
        });
    }

    if matches!(role, UserRole::Owner) {
        return ApprovalStatus::AutoApproved(AutoApprovalReason::Owner);
    }

    let mut lookup_keys = vec![(community.a_tag.clone(), post.id.to_ascii_lowercase())];
    if let Some(target_coord) = post_target_coordinate(&post.event) {
        lookup_keys.push((community.a_tag.clone(), target_coord));
    }

    let owner_only = matches!(role, UserRole::Moderator);

    let newest_removal = {
        let removals = REMOVALS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let mut best: Option<Removal> = None;
        for key in &lookup_keys {
            if let Some(rem) = removals.peek(key).filter(|r| {
                removal_applies_to_community(r, community)
                    && (!owner_only || community.pubkey.eq_ignore_ascii_case(&r.moderator_pubkey))
            }) {
                let replace = best.as_ref().is_none_or(|cur| {
                    rem.removed_at > cur.removed_at
                        || (rem.removed_at == cur.removed_at && rem.event_id < cur.event_id)
                });
                if replace {
                    best = Some(rem.clone());
                }
            }
        }
        best
    };

    let valid_approvals = {
        let deleted = DELETED_APPROVALS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let approvals = APPROVALS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let mut seen_ids = HashSet::new();
        let mut out = Vec::new();
        for key in &lookup_keys {
            if let Some(list) = approvals.peek(key) {
                for a in list {
                    let del_key = (
                        a.event_id.to_ascii_lowercase(),
                        a.moderator_pubkey.to_ascii_lowercase(),
                    );
                    if approval_applies_to_community(a, community)
                        && (!owner_only
                            || community.pubkey.eq_ignore_ascii_case(&a.moderator_pubkey))
                        && deleted.peek(&del_key).is_none()
                        && seen_ids.insert(a.event_id.clone())
                    {
                        out.push(a.clone());
                    }
                }
            }
        }
        out
    };

    match role {
        UserRole::Owner => ApprovalStatus::AutoApproved(AutoApprovalReason::Owner),
        UserRole::Moderator => match reconcile_moderation_actions(valid_approvals, newest_removal) {
            Some(ApprovalStatus::Removed(rem)) => ApprovalStatus::Removed(rem),
            _ => ApprovalStatus::AutoApproved(AutoApprovalReason::Moderator),
        },
        UserRole::ApprovedMember => {
            match reconcile_moderation_actions(valid_approvals, newest_removal) {
                Some(ApprovalStatus::Removed(rem)) => ApprovalStatus::Removed(rem),
                _ => ApprovalStatus::AutoApproved(AutoApprovalReason::ApprovedMember),
            }
        }
        UserRole::Pending | UserRole::Declined | UserRole::Visitor => {
            reconcile_moderation_actions(valid_approvals, newest_removal)
                .unwrap_or(ApprovalStatus::Pending)
        }
    }
}

/// Check if current user can moderate (is owner or moderator)
pub fn can_moderate(user_pubkey: &str, community: &Community) -> bool {
    is_community_moderator(user_pubkey, community)
}

/// Get detailed membership status for a user in a community (case-insensitive).
/// Priority: Owner > Moderator > Banned > Member > Declined > Pending > None
pub fn get_membership_status(user_pubkey: &str, community: &Community) -> MembershipStatus {
    let pk_lower = user_pubkey.to_ascii_lowercase();
    if community.pubkey.eq_ignore_ascii_case(&pk_lower) {
        return MembershipStatus::Owner;
    }
    if community
        .moderators
        .iter()
        .any(|m| m.eq_ignore_ascii_case(&pk_lower))
    {
        return MembershipStatus::Moderator;
    }
    if dioxus::core::Runtime::try_current().is_some() {
        if let Some(banned) = BANNED_MEMBERS_CACHE.resolve().get_tracked(&community.a_tag)
            && banned.contains(&pk_lower)
        {
            return MembershipStatus::Banned { reason: None };
        }
        if let Some(members) = APPROVED_MEMBERS_CACHE.resolve().get_tracked(&community.a_tag)
            && members.contains(&pk_lower)
        {
            return MembershipStatus::Member;
        }
        if let Some(declined) = DECLINED_MEMBERS_CACHE.resolve().get_tracked(&community.a_tag)
            && declined.contains(&pk_lower)
        {
            return MembershipStatus::Declined { reason: None };
        }
        if let Some(request) = USER_PENDING_REQUESTS.resolve().get_tracked(&community.a_tag)
            && request.user_pubkey.eq_ignore_ascii_case(&pk_lower)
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
    let has_rt = dioxus::core::Runtime::try_current().is_some();
    let mut result: Vec<CommunityWithMembership> = communities
        .into_iter()
        .map(|community| {
            let membership_status = user_pubkey
                .map(|pk| get_membership_status(pk, &community))
                .unwrap_or(MembershipStatus::None);
            let is_pinned = pinned_a_tags.contains(&community.a_tag);
            let pending_request_count = match &membership_status {
                MembershipStatus::Owner | MembershipStatus::Moderator if has_rt => {
                    PENDING_JOIN_REQUESTS_CACHE
                        .resolve()
                        .get_tracked(&community.a_tag)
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
    result.sort_compact_by(|a, b| {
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
                let a_name = a.community.display_name().to_ascii_lowercase();
                let b_name = b.community.display_name().to_ascii_lowercase();
                a_name.cmp(&b_name)
            }
            other => other,
        }
    });
    result
}

/// Build filter for a specific community by coordinate
pub fn community_by_coord_filter(pubkey: PublicKey, identifier: &str) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_COMMUNITY_DEFINITION))
        .author(pubkey)
        .identifier(identifier)
}

fn supported_post_kinds() -> Vec<Kind> {
    SUPPORTED_COMMUNITY_POST_KINDS
        .iter()
        .map(|&k| Kind::from_u16(k))
        .collect()
}

/// Build filter for community posts using uppercase `A` tag (NIP-22 root scope).
pub fn posts_filter_by_community(
    community_a_tag: &str,
    limit: usize,
    until: Option<u64>,
) -> Filter {
    let mut filter = Filter::new()
        .kinds(supported_post_kinds())
        .custom_tag(SingleLetterTag::UPPERCASE_A, community_a_tag)
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    filter
}

/// Build filter for community posts carrying lowercase `a` tags (NIP-72 kind-1/11/media/article posts).
pub fn legacy_posts_filter_by_community(
    community_a_tag: &str,
    limit: usize,
    until: Option<u64>,
) -> Filter {
    let mut filter = Filter::new()
        .kinds(supported_post_kinds())
        .custom_tag(SingleLetterTag::LOWERCASE_A, community_a_tag)
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    filter
}

/// Build filter for replies to a specific post within a community.
pub fn replies_filter(parent_event_id: &str, community_a_tag: &str, limit: usize) -> Filter {
    Filter::new()
        .kinds(vec![Kind::Comment, Kind::TextNote])
        .custom_tag(SingleLetterTag::UPPERCASE_A, community_a_tag)
        .custom_tag(SingleLetterTag::LOWERCASE_E, parent_event_id)
        .limit(limit)
}

/// Build filter for approval events (kind 4550), scoped strictly to community owner + moderators.
pub fn approvals_filter_by_community(community: &Community, limit: usize) -> Filter {
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_APPROVAL))
        .custom_tag(SingleLetterTag::LOWERCASE_A, &community.a_tag)
        .limit(limit);
    let mods = community_moderator_pubkeys(community);
    if !mods.is_empty() {
        filter = filter.authors(mods);
    }
    filter
}

/// Build filter for removal events (kind 4551), scoped strictly to community owner + moderators.
pub fn removals_filter_by_community(community: &Community) -> Filter {
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_REMOVAL))
        .custom_tag(SingleLetterTag::LOWERCASE_A, &community.a_tag);
    let mods = community_moderator_pubkeys(community);
    if !mods.is_empty() {
        filter = filter.authors(mods);
    }
    filter
}

/// Build a reply tree rooted at `root_post_id` (preserving orphan replies attached to root).
pub fn build_reply_tree_for_post(
    root_post_id: &str,
    replies: Vec<CommunityPost>,
) -> Vec<CommunityThread> {
    let known_ids: HashSet<String> = std::iter::once(root_post_id.to_string())
        .chain(replies.iter().map(|p| p.id.clone()))
        .collect();
    let mut children_map: HashMap<String, Vec<CommunityPost>> = HashMap::new();
    for reply in replies {
        if reply.id == root_post_id {
            continue;
        }
        let parent_key = reply
            .parent_id
            .as_ref()
            .filter(|pid| known_ids.contains(*pid))
            .cloned()
            .unwrap_or_else(|| root_post_id.to_string());
        children_map.entry(parent_key).or_default().push(reply);
    }
    for list in children_map.values_mut() {
        list.sort_compact_by_key(|p| p.created_at);
    }
    fn build_children(
        parent_id: &str,
        map: &HashMap<String, Vec<CommunityPost>>,
        depth: usize,
        max_depth: usize,
    ) -> Vec<CommunityThread> {
        if depth > max_depth {
            return Vec::new();
        }
        map.get(parent_id)
            .map(|posts| {
                posts
                    .iter()
                    .map(|post| CommunityThread {
                        post: post.clone(),
                        replies: build_children(&post.id, map, depth + 1, max_depth),
                        depth,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
    build_children(root_post_id, &children_map, 0, 12)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;

    fn signed(kind: u16, tags: Vec<Tag>, keys: &nostr::key::Keys) -> NostrEvent {
        EventBuilder::new(Kind::Custom(kind), "")
            .tags(tags)
            .finalize(keys)
            .unwrap()
    }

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

    fn moderation_event(kind: u16, keys: &nostr::key::Keys, a_tag: Option<&str>) -> NostrEvent {
        let post_id = "ab".repeat(32);
        let mut tags = vec![Tag::parse(["e", post_id.as_str()]).unwrap()];
        if let Some(a_tag) = a_tag {
            tags.push(Tag::parse(["a", a_tag]).unwrap());
        }
        signed(kind, tags, keys)
    }

    #[test]
    fn canonical_kind_numbers_match_nip72_extended_spec() {
        assert_eq!(KIND_COMMUNITY_DEFINITION, 34550);
        assert_eq!(KIND_APPROVED_MEMBERS, 34551);
        assert_eq!(KIND_DECLINED_MEMBERS, 34552);
        assert_eq!(KIND_BANNED_MEMBERS, 34553);
        assert_eq!(KIND_PINNED_POSTS, 34554);
        assert_eq!(KIND_PINNED_GROUPS, 34555);
        assert_eq!(KIND_APPROVAL, 4550);
        assert_eq!(KIND_REMOVAL, 4551);
        assert_eq!(KIND_JOIN_REQUEST, 4552);
        assert_eq!(KIND_LEAVE_REQUEST, 4553);
        assert_eq!(KIND_CLOSE_REPORT, 4554);
        assert_eq!(KIND_REPORT, 1984);
    }

    #[test]
    fn parse_moderation_events_capture_sender_and_community() {
        let keys = nostr::key::Keys::generate();
        let coord = format!("34550:{}:def", keys.public_key().to_hex());
        let event = moderation_event(KIND_REMOVAL, &keys, Some(&coord));
        let (post_id, removal) = parse_removal_event(&event).unwrap();
        assert_eq!(post_id, "ab".repeat(32));
        assert_eq!(removal.moderator_pubkey, keys.public_key().to_hex());
        assert_eq!(removal.community_a_tag.as_deref(), Some(coord.as_str()));
        let (_, unbound) =
            parse_removal_event(&moderation_event(KIND_REMOVAL, &keys, None)).unwrap();
        assert_eq!(unbound.community_a_tag, None);
        let event = moderation_event(KIND_APPROVAL, &keys, Some(&coord));
        let (post_id, approval) = parse_approval_event(&event).unwrap();
        assert_eq!(post_id, "ab".repeat(32));
        assert_eq!(approval.moderator_pubkey, keys.public_key().to_hex());
        assert_eq!(approval.community_a_tag.as_deref(), Some(coord.as_str()));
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
        let upper = make_community(&owner, &[moderator.public_key().to_hex().to_uppercase()]);
        assert!(is_community_moderator(
            &moderator.public_key().to_hex(),
            &upper
        ));
        let random = nostr::key::Keys::generate();
        assert!(!is_community_moderator(&random.public_key().to_hex(), &community));
        assert!(!is_community_moderator(&random.public_key().to_hex(), &upper));
    }

    #[test]
    fn forged_removal_is_ignored() {
        let owner = nostr::key::Keys::generate();
        let community = make_community(&owner, &[]);
        let attacker = nostr::key::Keys::generate();
        let event = moderation_event(KIND_REMOVAL, &attacker, Some(&community.a_tag));
        let (_, forged) = parse_removal_event(&event).unwrap();
        assert!(!removal_applies_to_community(&forged, &community));
        let event = moderation_event(KIND_REMOVAL, &owner, Some(&community.a_tag));
        let (_, legit) = parse_removal_event(&event).unwrap();
        assert!(removal_applies_to_community(&legit, &community));
    }

    #[test]
    fn removal_from_another_community_is_ignored() {
        let owner = nostr::key::Keys::generate();
        let viewed = make_community(&owner, &[]);
        let other =
            "34550:0000000000000000000000000000000000000000000000000000000000000000:other";
        let event = moderation_event(KIND_REMOVAL, &owner, Some(other));
        let (_, foreign) = parse_removal_event(&event).unwrap();
        assert!(!removal_applies_to_community(&foreign, &viewed));
        let event = moderation_event(KIND_REMOVAL, &owner, Some(&viewed.a_tag));
        let (_, own) = parse_removal_event(&event).unwrap();
        assert!(removal_applies_to_community(&own, &viewed));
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
        let event = moderation_event(KIND_REMOVAL, &owner, None);
        let (_, unbound) = parse_removal_event(&event).unwrap();
        assert!(!removal_applies_to_community(&unbound, &viewed));
        let event = moderation_event(KIND_APPROVAL, &owner, None);
        let (_, unbound_app) = parse_approval_event(&event).unwrap();
        assert!(!approval_applies_to_community(&unbound_app, &viewed));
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

        let mut cache = LruCache::new(NonZeroUsize::new(16).unwrap());
        let legit_ev = moderation_event(KIND_REMOVAL, &owner, Some(&comm_a.a_tag));
        let (post_id, legit) = parse_removal_event(&legit_ev).unwrap();
        cache_validated_removal(&mut cache, &comm_a, post_id.clone(), legit.clone());

        let forged_ev = moderation_event(KIND_REMOVAL, &attacker, Some(&comm_a.a_tag));
        let (_, forged) = parse_removal_event(&forged_ev).unwrap();
        cache_validated_removal(&mut cache, &comm_a, post_id.clone(), forged);

        let stored = cache.peek(&(comm_a.a_tag.clone(), post_id.clone())).unwrap();
        assert_eq!(stored.event_id, legit.event_id);
        assert!(cache.peek(&(comm_b.a_tag.clone(), post_id)).is_none());
    }

    #[test]
    fn cross_community_list_is_rejected_even_from_shared_moderator() {
        let owner_a = nostr::key::Keys::generate();
        let owner_b = nostr::key::Keys::generate();
        let shared_mod = nostr::key::Keys::generate();
        let comm_a = make_community(&owner_a, &[shared_mod.public_key().to_hex()]);
        let comm_b = make_community(&owner_b, &[shared_mod.public_key().to_hex()]);
        // List targets comm_a via `a` tag, even though `d` tag matches comm_b's `d_tag`.
        let list_for_a = signed(
            KIND_BANNED_MEMBERS,
            vec![
                Tag::identifier(comm_b.d_tag.clone()),
                Tag::parse(["a", comm_a.a_tag.as_str()]).unwrap(),
            ],
            &shared_mod,
        );
        assert!(community_list_targets_community(&list_for_a, &comm_a));
        assert!(!community_list_targets_community(&list_for_a, &comm_b));
        assert!(newest_community_list_event(vec![list_for_a], &comm_b).is_none());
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
        let picked = newest_members_list_event(
            vec![older.clone(), foreign.clone(), newer.clone()],
            owner.public_key(),
        );
        assert_eq!(picked.map(|event| event.id), Some(newer.id));
        let picked = newest_members_list_event(
            vec![older.clone(), foreign.clone()],
            owner.public_key(),
        );
        assert_eq!(picked.map(|event| event.id), Some(older.id));
        assert!(newest_members_list_event(vec![foreign], owner.public_key()).is_none());
        assert!(newest_members_list_event(vec![], owner.public_key()).is_none());
    }

    #[test]
    fn reconcile_moderation_actions_uses_newest_moderator_timestamp() {
        let older_removal = Removal {
            event_id: "11".repeat(32),
            moderator_pubkey: "aa".repeat(32),
            removed_at: 1_000,
            reason: Some("spam".to_string()),
            community_a_tag: Some("34550:aa:test".to_string()),
        };
        let newer_approval = Approval {
            event_id: "22".repeat(32),
            moderator_pubkey: "aa".repeat(32),
            approved_at: 1_500,
            community_a_tag: Some("34550:aa:test".to_string()),
        };
        let older_approval = Approval {
            event_id: "33".repeat(32),
            moderator_pubkey: "aa".repeat(32),
            approved_at: 900,
            community_a_tag: Some("34550:aa:test".to_string()),
        };
        let same_ts_approval = Approval {
            event_id: "44".repeat(32),
            moderator_pubkey: "aa".repeat(32),
            approved_at: 1_000,
            community_a_tag: Some("34550:aa:test".to_string()),
        };

        assert!(matches!(
            reconcile_moderation_actions(vec![newer_approval], Some(older_removal.clone())),
            Some(ApprovalStatus::Approved(_))
        ));
        assert!(matches!(
            reconcile_moderation_actions(vec![older_approval], Some(older_removal.clone())),
            Some(ApprovalStatus::Removed(_))
        ));
        // Ties fail closed in favor of removal.
        assert!(matches!(
            reconcile_moderation_actions(vec![same_ts_approval], Some(older_removal)),
            Some(ApprovalStatus::Removed(_))
        ));
        assert!(reconcile_moderation_actions(vec![], None).is_none());
    }

    #[test]
    fn parse_approval_for_community_supports_multi_community_replaceable_and_embedded_checks() {
        let owner = nostr::key::Keys::generate();
        let author = nostr::key::Keys::generate();
        let impersonator = nostr::key::Keys::generate();
        let community = make_community(&owner, &[]);
        let other_comm = format!("34550:{}:other", owner.public_key().to_hex());

        let article = EventBuilder::new(Kind::LongFormTextNote, "hello article")
            .tags(vec![
                Tag::identifier("slug-1"),
                Tag::parse(["a", community.a_tag.as_str()]).unwrap(),
            ])
            .finalize(&author)
            .unwrap();
        let article_coord = format!("30023:{}:slug-1", author.public_key().to_hex());

        // Multi-community `a` tags + non-34550 addressable target `a` tag first + verified embedded JSON
        let multi_approval = EventBuilder::new(
            Kind::Custom(KIND_APPROVAL),
            serde_json::to_string(&article).unwrap(),
        )
        .tags(vec![
            Tag::parse(["a", article_coord.as_str()]).unwrap(),
            Tag::parse(["a", other_comm.as_str()]).unwrap(),
            Tag::parse(["a", community.a_tag.as_str()]).unwrap(),
            Tag::parse(["p", author.public_key().to_hex().as_str()]).unwrap(),
            Tag::parse(["k", "30023"]).unwrap(),
        ])
        .finalize(&owner)
        .unwrap();

        let (keys, approval, embedded) =
            parse_approval_for_community(&multi_approval, &community).expect("should parse");
        assert_eq!(approval.community_a_tag.as_deref(), Some(community.a_tag.as_str()));
        assert!(keys.contains(&article.id.to_hex()));
        assert!(keys.contains(&article_coord));
        assert_eq!(embedded.as_ref().map(|e| e.id), Some(article.id));

        // Embedded event whose author does NOT match the `p` tag must be rejected as embedded recovery
        let mismatched_p = EventBuilder::new(
            Kind::Custom(KIND_APPROVAL),
            serde_json::to_string(&article).unwrap(),
        )
        .tags(vec![
            Tag::parse(["a", community.a_tag.as_str()]).unwrap(),
            Tag::parse(["e", article.id.to_hex().as_str()]).unwrap(),
            Tag::parse(["p", impersonator.public_key().to_hex().as_str()]).unwrap(),
        ])
        .finalize(&owner)
        .unwrap();
        let (_, _, bad_embedded) =
            parse_approval_for_community(&mismatched_p, &community).expect("tag approval ok");
        assert!(bad_embedded.is_none());
    }
}
