//! NIP-72 Moderated Communities + Extended Community Protocol
//!
//! Pure protocol types, parsers, validation helpers, and tag builders for:
//! - `34550`: Community Definition (with `relay` markers, `t` categories, `image` dims, `banner`, `rules`)
//! - `34551`: Approved Members List **and** NIP-9B Structured Community Rules (dual-spec safe discrimination)
//! - `34552`: Declined Members List
//! - `34553`: Banned Members List
//! - `34554`: Pinned Posts List
//! - `34555`: Pinned Groups List (read-side interop alongside NIP-51 `10004`)
//! - `4550`: Post Approval (including verified embedded post JSON recovery)
//! - `4551`: Post Removal
//! - `4552`: Join Request
//! - `4553`: Leave Request
//! - `4554`: Close Report
//! - `1984`: NIP-56 Community Reports (scoped by `a` tag)
//! - Multi-kind community posts (`1111`, `1`, `11`, `6`, `16`, `20`, `21`, `22`, `30023`, `1068`)
//! - NIP-09 `kind 5` deletion extraction for un-approvals

use nostr::event::{Event, EventId, Kind, Tag, Tags};
use nostr::key::PublicKey;
use nostr::nips::nip01::Coordinate;
use nostr::nips::nip19::{Nip19Coordinate, ToBech32};
use nostr::types::url::RelayUrl;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const KIND_COMMUNITY_DEFINITION: u16 = 34550;
pub const KIND_APPROVED_MEMBERS: u16 = 34551;
pub const KIND_DECLINED_MEMBERS: u16 = 34552;
pub const KIND_BANNED_MEMBERS: u16 = 34553;
pub const KIND_PINNED_POSTS: u16 = 34554;
pub const KIND_PINNED_GROUPS: u16 = 34555;
pub const KIND_APPROVAL: u16 = 4550;
pub const KIND_REMOVAL: u16 = 4551;
pub const KIND_JOIN_REQUEST: u16 = 4552;
pub const KIND_LEAVE_REQUEST: u16 = 4553;
pub const KIND_CLOSE_REPORT: u16 = 4554;
pub const KIND_REPORT: u16 = 1984;
pub const KIND_COMMUNITY_POST: u16 = 1111;

/// Event kinds accepted as community posts/replies in NIP-72 feeds.
pub const SUPPORTED_COMMUNITY_POST_KINDS: &[u16] =
    &[1111, 1, 11, 6, 16, 20, 21, 22, 30023, 1068];

/// NIP-72 `relay` tag role marker on kind `34550` community definitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommunityRelayMarker {
    Author,
    Requests,
    Approvals,
}

impl CommunityRelayMarker {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Author => "author",
            Self::Requests => "requests",
            Self::Approvals => "approvals",
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "author" => Some(Self::Author),
            "requests" => Some(Self::Requests),
            "approvals" => Some(Self::Approvals),
            _ => None,
        }
    }
}

/// Relay hint attached to a kind `34550` community definition.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CommunityRelay {
    pub url: String,
    pub marker: Option<CommunityRelayMarker>,
}

/// Parsed kind `34550` community definition.
#[derive(Clone, Debug, PartialEq)]
pub struct CommunityDefinition {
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
    pub event: Event,
}

impl CommunityDefinition {
    pub fn display_name(&self) -> &str {
        self.name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&self.d_tag)
    }

    pub fn is_owner(&self, pubkey: &str) -> bool {
        !pubkey.is_empty() && self.pubkey.eq_ignore_ascii_case(pubkey)
    }

    pub fn is_moderator(&self, pubkey: &str) -> bool {
        !pubkey.is_empty()
            && self
                .moderators
                .iter()
                .any(|m| m.eq_ignore_ascii_case(pubkey))
    }

    pub fn can_moderate(&self, pubkey: &str) -> bool {
        self.is_owner(pubkey) || self.is_moderator(pubkey)
    }

    /// Return relay URLs matching `marker` (or unmarked general relays).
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

    /// Return all unique relay URLs advertised by this community.
    pub fn all_relay_urls(&self) -> Vec<String> {
        self.relays_for(None)
    }

    /// Best single relay hint URL for embedding in tags.
    pub fn primary_relay_hint(&self, marker: Option<CommunityRelayMarker>) -> Option<String> {
        self.relays_for(marker).into_iter().next()
    }
}

/// Approved members list parsed from a non-rule kind `34551` event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovedMembersList {
    pub community_a_tag: Option<String>,
    pub d_tag: Option<String>,
    pub author: String,
    pub pubkeys: Vec<String>,
    pub created_at: u64,
}

/// NIP-9B structured community rules parsed from a rule-bearing kind `34551` event.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommunityStructuredRules {
    pub community_a_tag: Option<String>,
    pub d_tag: Option<String>,
    pub author: String,
    pub allowed_kinds: Vec<u16>,
    pub denied_pubkeys: Vec<String>,
    pub wot_min_depth: Option<u32>,
    pub max_event_size: Option<usize>,
    pub custom_rules: Vec<(String, String)>,
    pub summary: Option<String>,
    pub created_at: u64,
}

/// Safe read-side discriminator for kind `34551` events, which carry either
/// an Approved Members List (NIP-72 extended) or NIP-9B structured rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind34551Payload {
    ApprovedMembers(ApprovedMembersList),
    StructuredRules(CommunityStructuredRules),
}

/// Parsed kind `4550` post approval.
#[derive(Clone, Debug, PartialEq)]
pub struct CommunityApproval {
    pub event_id: String,
    pub post_id: String,
    pub moderator_pubkey: String,
    pub approved_at: u64,
    pub community_a_tag: Option<String>,
    /// Verified embedded post event recovered from `4550.content`, if valid JSON
    /// matching `post_id` with a valid Schnorr signature.
    pub embedded_event: Option<Event>,
}

/// Parsed kind `4551` post removal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommunityRemoval {
    pub event_id: String,
    pub post_id: String,
    pub moderator_pubkey: String,
    pub removed_at: u64,
    pub reason: Option<String>,
    pub community_a_tag: Option<String>,
}

/// Parsed kind `4552` join request.
#[derive(Clone, Debug, PartialEq)]
pub struct CommunityJoinRequest {
    pub id: String,
    pub community_a_tag: String,
    pub user_pubkey: String,
    pub reason: Option<String>,
    pub created_at: u64,
    pub event: Event,
}

/// Parsed kind `4553` leave request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommunityLeaveRequest {
    pub id: String,
    pub community_a_tag: String,
    pub user_pubkey: String,
    pub reason: Option<String>,
    pub created_at: u64,
}

/// Parsed kind `4554` moderator close-report resolution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommunityCloseReport {
    pub event_id: String,
    pub report_id: String,
    pub community_a_tag: Option<String>,
    pub moderator_pubkey: String,
    pub reason: Option<String>,
    pub closed_at: u64,
}

/// Parsed NIP-56 kind `1984` report scoped to a community.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommunityReport {
    pub id: String,
    pub community_a_tag: String,
    pub reporter_pubkey: String,
    pub target_event_id: Option<String>,
    pub target_pubkey: Option<String>,
    pub report_type: String,
    pub reason: Option<String>,
    pub created_at: u64,
    pub closed_by: Option<String>,
    pub close_reason: Option<String>,
    pub closed_at: Option<u64>,
}

impl CommunityReport {
    pub fn is_closed(&self) -> bool {
        self.closed_by.is_some()
    }
}

/// Parsed community post or reply (multi-kind).
#[derive(Clone, Debug, PartialEq)]
pub struct ParsedCommunityPost {
    pub id: String,
    pub pubkey: String,
    pub content: String,
    pub title: Option<String>,
    pub community_a_tag: String,
    pub parent_id: Option<String>,
    pub parent_pubkey: Option<String>,
    pub kind: u16,
    pub created_at: u64,
    pub is_top_level: bool,
    pub event: Event,
}

/// Pinned group entry from kind `34555` (`a` tag + optional relay hint).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinnedGroupRef {
    pub a_tag: String,
    pub relay_hint: Option<String>,
}

fn first_tag_val(tags: &Tags, name: &str) -> Option<String> {
    tags.iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some(name))
        .and_then(|t| t.as_slice().get(1))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn parse_dims(raw: &str) -> Option<(u32, u32)> {
    let trimmed = raw.trim();
    let (w, h) = trimmed
        .split_once('x')
        .or_else(|| trimmed.split_once('X'))?;
    let width = w.trim().parse::<u32>().ok()?;
    let height = h.trim().parse::<u32>().ok()?;
    if width > 0 && height > 0 {
        Some((width, height))
    } else {
        None
    }
}

/// Normalize a `34550:<pubkey>:<d>` coordinate by lowercasing the hex pubkey component.
pub fn normalize_coordinate(coord: &str) -> Option<String> {
    let mut parts = coord.trim().splitn(3, ':');
    let kind_str = parts.next()?;
    let pk_str = parts.next()?;
    let d_tag = parts.next()?;
    let kind_num: u16 = kind_str.parse().ok()?;
    if kind_num != KIND_COMMUNITY_DEFINITION {
        return None;
    }
    let pk = PublicKey::from_hex(pk_str).ok()?;
    Some(format!("{}:{}:{}", KIND_COMMUNITY_DEFINITION, pk.to_hex(), d_tag))
}

/// Compare two community coordinates case-insensitively on the pubkey segment.
pub fn coordinates_match(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    match (normalize_coordinate(a), normalize_coordinate(b)) {
        (Some(na), Some(nb)) => na == nb,
        _ => false,
    }
}

/// Extract all `34550:` community coordinates referenced via `A` or `a` tags on an event.
pub fn extract_community_coordinates(tags: &Tags) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for tag in tags.iter() {
        let slice = tag.as_slice();
        if matches!(slice.first().map(|s| s.as_str()), Some("A") | Some("a"))
            && let Some(val) = slice.get(1)
            && let Some(norm) = normalize_coordinate(val)
            && seen.insert(norm.clone())
        {
            out.push(norm);
        }
    }
    out
}

/// Parse a kind `34550` community definition event.
pub fn parse_community_definition(event: &Event) -> Option<CommunityDefinition> {
    if event.kind.as_u16() != KIND_COMMUNITY_DEFINITION {
        return None;
    }
    let d_tag = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("d"))
        .and_then(|t| t.as_slice().get(1))
        .map(|s| s.to_string())?;
    let name = first_tag_val(&event.tags, "name");
    let description = first_tag_val(&event.tags, "description");
    let (image, image_dims) = event
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(|s| s.as_str()) == Some("image"))
        .map(|t| {
            let slice = t.as_slice();
            let url = slice
                .get(1)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let dims = slice.get(2).and_then(|s| parse_dims(s));
            (url, dims)
        })
        .unwrap_or((None, None));
    let banner = first_tag_val(&event.tags, "banner");
    let rules = first_tag_val(&event.tags, "rules");

    let mut seen_cats = HashSet::new();
    let mut categories = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) == Some("t")
            && let Some(raw) = slice.get(1)
        {
            let cleaned = raw.trim().trim_start_matches('#').to_string();
            if !cleaned.is_empty() && seen_cats.insert(cleaned.to_ascii_lowercase()) {
                categories.push(cleaned);
            }
        }
    }

    let mut seen_mods = HashSet::new();
    let mut moderators = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) == Some("p")
            && slice
                .get(3)
                .is_some_and(|r| r.eq_ignore_ascii_case("moderator"))
            && let Some(raw_pk) = slice.get(1)
        {
            let normalized = PublicKey::from_hex(raw_pk.trim())
                .map(|pk| pk.to_hex())
                .unwrap_or_else(|_| raw_pk.trim().to_string());
            if !normalized.is_empty() && seen_mods.insert(normalized.to_ascii_lowercase()) {
                moderators.push(normalized);
            }
        }
    }

    let mut seen_relays = HashSet::new();
    let mut relays = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) == Some("relay")
            && let Some(raw_url) = slice.get(1)
        {
            let trimmed = raw_url.trim().trim_end_matches('/');
            if let Ok(parsed_url) = RelayUrl::parse(trimmed) {
                let url_str = parsed_url.to_string();
                let marker = slice.get(2).and_then(|m| CommunityRelayMarker::from_str(m));
                if seen_relays.insert((url_str.to_ascii_lowercase(), marker)) {
                    relays.push(CommunityRelay {
                        url: url_str,
                        marker,
                    });
                }
            }
        }
    }

    let owner_hex = event.pubkey.to_hex();
    let a_tag = format!("{}:{}:{}", KIND_COMMUNITY_DEFINITION, owner_hex, d_tag);
    let coord =
        Coordinate::new(Kind::Custom(KIND_COMMUNITY_DEFINITION), event.pubkey).identifier(&d_tag);
    let relay_hints: Vec<RelayUrl> = relays
        .iter()
        .filter_map(|r| RelayUrl::parse(&r.url).ok())
        .take(3)
        .collect();
    let naddr = if relay_hints.is_empty() {
        coord.to_bech32().ok()?
    } else {
        Nip19Coordinate::new(coord, relay_hints).to_bech32().ok()?
    };

    Some(CommunityDefinition {
        id: event.id.to_hex(),
        pubkey: owner_hex,
        d_tag,
        name,
        description,
        image,
        image_dims,
        banner,
        rules,
        categories,
        moderators,
        relays,
        a_tag,
        naddr,
        created_at: event.created_at.as_secs(),
        event: event.clone(),
    })
}

/// Extract normalized lowercase hex pubkeys from `p` tags (dropping invalid entries).
pub fn extract_member_pubkeys(event: &Event) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) == Some("p")
            && let Some(raw) = slice.get(1)
            && let Ok(pk) = PublicKey::from_hex(raw.trim())
        {
            let hex = pk.to_hex();
            if seen.insert(hex.clone()) {
                out.push(hex);
            }
        }
    }
    out
}

/// Inspect and safely discriminate a kind `34551` event between an Approved Members
/// List and NIP-9B Structured Community Rules.
pub fn parse_kind_34551(event: &Event) -> Option<Kind34551Payload> {
    if event.kind.as_u16() != KIND_APPROVED_MEMBERS {
        return None;
    }
    let d_tag = first_tag_val(&event.tags, "d");
    let community_a_tag = first_tag_val(&event.tags, "a")
        .and_then(|a| normalize_coordinate(&a).or(Some(a)))
        .or_else(|| d_tag.as_deref().and_then(normalize_coordinate));

    let has_nip9b_markers = event.tags.iter().any(|t| {
        let s = t.as_slice();
        match s.first().map(|x| x.as_str()) {
            Some("k") | Some("wot") | Some("max_event_size") | Some("max_size") => true,
            Some("p") => s
                .get(2)
                .or_else(|| s.get(3))
                .is_some_and(|m| m.eq_ignore_ascii_case("deny") || m.eq_ignore_ascii_case("allow")),
            _ => false,
        }
    });

    if has_nip9b_markers {
        let mut allowed_kinds = Vec::new();
        let mut denied_pubkeys = Vec::new();
        let mut wot_min_depth = None;
        let mut max_event_size = None;
        let mut custom_rules = Vec::new();

        for tag in event.tags.iter() {
            let s = tag.as_slice();
            match s.first().map(|x| x.as_str()) {
                Some("k") => {
                    if let Some(val) = s.get(1)
                        && let Ok(k) = val.trim().parse::<u16>()
                        && !allowed_kinds.contains(&k)
                    {
                        allowed_kinds.push(k);
                    }
                }
                Some("p") => {
                    let is_deny = s
                        .get(2)
                        .or_else(|| s.get(3))
                        .is_some_and(|m| m.eq_ignore_ascii_case("deny"));
                    if is_deny
                        && let Some(raw_pk) = s.get(1)
                        && let Ok(pk) = PublicKey::from_hex(raw_pk.trim())
                    {
                        let hex = pk.to_hex();
                        if !denied_pubkeys.contains(&hex) {
                            denied_pubkeys.push(hex);
                        }
                    }
                }
                Some("wot") => {
                    if let Some(val) = s.get(1)
                        && let Ok(depth) = val.trim().parse::<u32>()
                    {
                        wot_min_depth = Some(depth);
                    }
                }
                Some("max_event_size") | Some("max_size") => {
                    if let Some(val) = s.get(1)
                        && let Ok(bytes) = val.trim().parse::<usize>()
                    {
                        max_event_size = Some(bytes);
                    }
                }
                Some(other) if !matches!(other, "d" | "a" | "alt" | "client") => {
                    if let Some(val) = s.get(1) {
                        custom_rules.push((other.to_string(), val.clone()));
                    }
                }
                _ => {}
            }
        }

        let summary = if event.content.trim().is_empty() {
            None
        } else {
            Some(event.content.trim().to_string())
        };

        return Some(Kind34551Payload::StructuredRules(CommunityStructuredRules {
            community_a_tag,
            d_tag,
            author: event.pubkey.to_hex(),
            allowed_kinds,
            denied_pubkeys,
            wot_min_depth,
            max_event_size,
            custom_rules,
            summary,
            created_at: event.created_at.as_secs(),
        }));
    }

    Some(Kind34551Payload::ApprovedMembers(ApprovedMembersList {
        community_a_tag,
        d_tag,
        author: event.pubkey.to_hex(),
        pubkeys: extract_member_pubkeys(event),
        created_at: event.created_at.as_secs(),
    }))
}

/// Validate a draft community post against optional NIP-9B structured rules.
/// Returns a list of human-readable warning messages (empty if compliant).
pub fn validate_draft_against_rules(
    rules: &CommunityStructuredRules,
    author_pubkey: &str,
    event_kind: u16,
    content_bytes: usize,
) -> Vec<String> {
    let mut warnings = Vec::new();
    if !author_pubkey.is_empty()
        && rules
            .denied_pubkeys
            .iter()
            .any(|p| p.eq_ignore_ascii_case(author_pubkey))
    {
        warnings.push("Your pubkey is listed in this community's deny rules.".to_string());
    }
    if !rules.allowed_kinds.is_empty() && !rules.allowed_kinds.contains(&event_kind) {
        let allowed_str = rules
            .allowed_kinds
            .iter()
            .map(|k| k.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        warnings.push(format!(
            "This community restricts posts to kinds [{}] (draft is kind {}).",
            allowed_str, event_kind
        ));
    }
    if let Some(max_bytes) = rules.max_event_size
        && content_bytes > max_bytes
    {
        warnings.push(format!(
            "Post size ({} bytes) exceeds community maximum ({} bytes).",
            content_bytes, max_bytes
        ));
    }
    warnings
}

/// Parse a community post/reply targeting `community_a_tag`.
///
/// Supports multi-`a`-tag cross-posts, NIP-22 (`kind 1111`), NIP-10 (`kind 1`),
/// and extended post kinds (`11`, `6`, `16`, `20`, `21`, `22`, `30023`, `1068`).
pub fn parse_community_post(event: &Event, community_a_tag: &str) -> Option<ParsedCommunityPost> {
    let kind = event.kind.as_u16();
    if !SUPPORTED_COMMUNITY_POST_KINDS.contains(&kind) {
        return None;
    }

    let mut matching_big_a = false;
    let mut matching_small_a = false;
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        let Some(tag_name) = slice.first().map(|s| s.as_str()) else {
            continue;
        };
        let Some(val) = slice.get(1) else {
            continue;
        };
        if tag_name == "A" && coordinates_match(val, community_a_tag) {
            matching_big_a = true;
        } else if tag_name == "a" && coordinates_match(val, community_a_tag) {
            matching_small_a = true;
        }
    }
    if !matching_big_a && !matching_small_a {
        return None;
    }

    // Determine parent event ID:
    // 1. For NIP-22 (kind 1111): if BOTH `A` and `a` point to this community (and `k` is
    //    omitted or `"34550"`), it's a top-level post even if a third-party client added an `e` tag.
    // 2. Otherwise inspect `e` tags, respecting NIP-10 markers (`reply` > `root` > unmarked;
    //    ignoring `mention` markers).
    let small_k = first_tag_val(&event.tags, "k");
    let nip22_top_level = kind == KIND_COMMUNITY_POST
        && matching_big_a
        && matching_small_a
        && small_k
            .as_deref()
            .is_none_or(|k| k == "34550");

    let parent_id = if nip22_top_level {
        None
    } else {
        extract_reply_parent_id(&event.tags)
    };
    let is_top_level = parent_id.is_none();

    let parent_pubkey = if !is_top_level {
        event
            .tags
            .iter()
            .rfind(|t| t.as_slice().first().map(|s| s.as_str()) == Some("p"))
            .and_then(|t| t.as_slice().get(1))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };

    let title = first_tag_val(&event.tags, "title")
        .or_else(|| first_tag_val(&event.tags, "subject"));

    let canonical_coord =
        normalize_coordinate(community_a_tag).unwrap_or_else(|| community_a_tag.to_string());

    Some(ParsedCommunityPost {
        id: event.id.to_hex(),
        pubkey: event.pubkey.to_hex(),
        content: event.content.clone(),
        title,
        community_a_tag: canonical_coord,
        parent_id,
        parent_pubkey,
        kind,
        created_at: event.created_at.as_secs(),
        is_top_level,
        event: event.clone(),
    })
}

/// Extract parent event ID from `e` tags using NIP-10 marker priority (`reply` > `root` > last unmarked),
/// explicitly skipping `mention`-marked tags.
fn extract_reply_parent_id(tags: &Tags) -> Option<String> {
    let mut reply_marked: Option<String> = None;
    let mut root_marked: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();

    for tag in tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) != Some("e") {
            continue;
        }
        let Some(eid) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) else {
            continue;
        };
        let marker = slice.get(3).map(|s| s.trim().to_ascii_lowercase());
        match marker.as_deref() {
            Some("mention") => continue,
            Some("reply") => reply_marked = Some(eid.to_string()),
            Some("root") => root_marked = Some(eid.to_string()),
            _ => positional.push(eid.to_string()),
        }
    }

    reply_marked
        .or(root_marked)
        .or_else(|| positional.into_iter().last())
}

/// Parse a kind `4550` approval event, including optional signature-verified embedded post JSON.
pub fn parse_approval(event: &Event) -> Option<CommunityApproval> {
    if event.kind.as_u16() != KIND_APPROVAL {
        return None;
    }
    let post_id = first_tag_val(&event.tags, "e")?;
    let community_a_tag = first_tag_val(&event.tags, "a")
        .map(|a| normalize_coordinate(&a).unwrap_or(a));

    let embedded_event = if !event.content.trim().is_empty() {
        serde_json::from_str::<Event>(event.content.trim())
            .ok()
            .filter(|embedded| {
                embedded.id.to_hex().eq_ignore_ascii_case(&post_id) && embedded.verify().is_ok()
            })
    } else {
        None
    };

    Some(CommunityApproval {
        event_id: event.id.to_hex(),
        post_id,
        moderator_pubkey: event.pubkey.to_hex(),
        approved_at: event.created_at.as_secs(),
        community_a_tag,
        embedded_event,
    })
}

/// Parse a kind `4551` post removal event.
pub fn parse_removal(event: &Event) -> Option<CommunityRemoval> {
    if event.kind.as_u16() != KIND_REMOVAL {
        return None;
    }
    let post_id = first_tag_val(&event.tags, "e")?;
    let community_a_tag = first_tag_val(&event.tags, "a")
        .map(|a| normalize_coordinate(&a).unwrap_or(a));
    let reason = if event.content.trim().is_empty() {
        None
    } else {
        Some(event.content.trim().to_string())
    };
    Some(CommunityRemoval {
        event_id: event.id.to_hex(),
        post_id,
        moderator_pubkey: event.pubkey.to_hex(),
        removed_at: event.created_at.as_secs(),
        reason,
        community_a_tag,
    })
}

/// Parse a kind `4552` join request event.
pub fn parse_join_request(event: &Event) -> Option<CommunityJoinRequest> {
    if event.kind.as_u16() != KIND_JOIN_REQUEST {
        return None;
    }
    let raw_a = first_tag_val(&event.tags, "a")?;
    let community_a_tag = normalize_coordinate(&raw_a).unwrap_or(raw_a);
    let reason = if event.content.trim().is_empty() {
        None
    } else {
        Some(event.content.trim().to_string())
    };
    Some(CommunityJoinRequest {
        id: event.id.to_hex(),
        community_a_tag,
        user_pubkey: event.pubkey.to_hex(),
        reason,
        created_at: event.created_at.as_secs(),
        event: event.clone(),
    })
}

/// Parse a kind `4553` leave request event.
pub fn parse_leave_request(event: &Event) -> Option<CommunityLeaveRequest> {
    if event.kind.as_u16() != KIND_LEAVE_REQUEST {
        return None;
    }
    let raw_a = first_tag_val(&event.tags, "a")?;
    let community_a_tag = normalize_coordinate(&raw_a).unwrap_or(raw_a);
    let reason = if event.content.trim().is_empty() {
        None
    } else {
        Some(event.content.trim().to_string())
    };
    Some(CommunityLeaveRequest {
        id: event.id.to_hex(),
        community_a_tag,
        user_pubkey: event.pubkey.to_hex(),
        reason,
        created_at: event.created_at.as_secs(),
    })
}

/// Parse a kind `4554` close-report event.
pub fn parse_close_report(event: &Event) -> Option<CommunityCloseReport> {
    if event.kind.as_u16() != KIND_CLOSE_REPORT {
        return None;
    }
    let report_id = first_tag_val(&event.tags, "e")?;
    let community_a_tag = first_tag_val(&event.tags, "a")
        .map(|a| normalize_coordinate(&a).unwrap_or(a));
    let reason = if event.content.trim().is_empty() {
        None
    } else {
        Some(event.content.trim().to_string())
    };
    Some(CommunityCloseReport {
        event_id: event.id.to_hex(),
        report_id,
        community_a_tag,
        moderator_pubkey: event.pubkey.to_hex(),
        reason,
        closed_at: event.created_at.as_secs(),
    })
}

/// Parse a NIP-56 kind `1984` report scoped to a community via an `a` tag.
pub fn parse_community_report(event: &Event) -> Option<CommunityReport> {
    if event.kind.as_u16() != KIND_REPORT {
        return None;
    }
    let raw_a = event
        .tags
        .iter()
        .find_map(|t| {
            let s = t.as_slice();
            if s.first().map(|x| x.as_str()) == Some("a") {
                s.get(1)
                    .and_then(|v| normalize_coordinate(v))
            } else {
                None
            }
        })?;

    let mut target_event_id: Option<String> = None;
    let mut target_pubkey: Option<String> = None;
    let mut report_type: Option<String> = None;

    for tag in event.tags.iter() {
        let s = tag.as_slice();
        match s.first().map(|x| x.as_str()) {
            Some("e") => {
                if target_event_id.is_none()
                    && let Some(eid) = s.get(1).map(|v| v.trim()).filter(|v| !v.is_empty())
                {
                    target_event_id = Some(eid.to_string());
                }
                if report_type.is_none()
                    && let Some(rt) = s.get(2).map(|v| v.trim()).filter(|v| !v.is_empty())
                {
                    report_type = Some(rt.to_string());
                }
            }
            Some("p") => {
                if target_pubkey.is_none()
                    && let Some(pk) = s.get(1).map(|v| v.trim()).filter(|v| !v.is_empty())
                {
                    target_pubkey = Some(pk.to_string());
                }
                if report_type.is_none()
                    && let Some(rt) = s.get(2).map(|v| v.trim()).filter(|v| !v.is_empty())
                {
                    report_type = Some(rt.to_string());
                }
            }
            Some("report") | Some("l") => {
                if report_type.is_none()
                    && let Some(rt) = s.get(1).map(|v| v.trim()).filter(|v| !v.is_empty())
                {
                    report_type = Some(rt.to_string());
                }
            }
            _ => {}
        }
    }

    let reason = if event.content.trim().is_empty() {
        None
    } else {
        Some(event.content.trim().to_string())
    };

    Some(CommunityReport {
        id: event.id.to_hex(),
        community_a_tag: raw_a,
        reporter_pubkey: event.pubkey.to_hex(),
        target_event_id,
        target_pubkey,
        report_type: report_type.unwrap_or_else(|| "other".to_string()),
        reason,
        created_at: event.created_at.as_secs(),
        closed_by: None,
        close_reason: None,
        closed_at: None,
    })
}

/// Parse ordered, deduplicated pinned post event IDs from a kind `34554` event.
pub fn parse_pinned_posts(event: &Event) -> Vec<String> {
    if event.kind.as_u16() != KIND_PINNED_POSTS {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for tag in event.tags.iter() {
        let s = tag.as_slice();
        if s.first().map(|x| x.as_str()) == Some("e")
            && let Some(raw) = s.get(1)
            && let Ok(eid) = EventId::from_hex(raw.trim())
        {
            let hex = eid.to_hex();
            if seen.insert(hex.clone()) {
                out.push(hex);
            }
        }
    }
    out
}

/// Parse ordered, deduplicated pinned community coordinates from a kind `34555` event.
pub fn parse_pinned_groups(event: &Event) -> Vec<PinnedGroupRef> {
    if event.kind.as_u16() != KIND_PINNED_GROUPS {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for tag in event.tags.iter() {
        let s = tag.as_slice();
        if s.first().map(|x| x.as_str()) == Some("a")
            && let Some(raw) = s.get(1)
            && let Some(norm) = normalize_coordinate(raw)
            && seen.insert(norm.clone())
        {
            let relay_hint = s
                .get(2)
                .map(|r| r.trim().to_string())
                .filter(|r| !r.is_empty());
            out.push(PinnedGroupRef {
                a_tag: norm,
                relay_hint,
            });
        }
    }
    out
}

/// Extract target event IDs from a NIP-09 kind `5` deletion event.
pub fn parse_deleted_event_ids(event: &Event) -> Vec<String> {
    if event.kind != Kind::EventDeletion {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for tag in event.tags.iter() {
        let s = tag.as_slice();
        if s.first().map(|x| x.as_str()) == Some("e")
            && let Some(raw) = s.get(1)
            && let Ok(eid) = EventId::from_hex(raw.trim())
        {
            let hex = eid.to_hex();
            if seen.insert(hex.clone()) {
                out.push(hex);
            }
        }
    }
    out
}

/// Parameters for building a kind `34550` community definition tag list.
#[derive(Clone, Debug, Default)]
pub struct CommunityDefinitionParams<'a> {
    pub identifier: &'a str,
    pub name: &'a str,
    pub description: Option<&'a str>,
    pub image: Option<&'a str>,
    pub image_dims: Option<(u32, u32)>,
    pub banner: Option<&'a str>,
    pub rules: Option<&'a str>,
    pub categories: &'a [String],
    pub moderators: &'a [String],
    pub relays: &'a [CommunityRelay],
}

/// Build canonical NIP-72 tags for a kind `34550` community definition event.
pub fn build_community_definition_tags(params: &CommunityDefinitionParams<'_>) -> Vec<Tag> {
    let mut tags: Vec<Tag> = vec![
        Tag::identifier(params.identifier.trim()),
        Tag::custom("name", vec![params.name.trim().to_string()]),
    ];
    if let Some(desc) = params.description.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("description", vec![desc.to_string()]));
    }
    if let Some(img) = params.image.map(str::trim).filter(|s| !s.is_empty()) {
        let mut vals = vec![img.to_string()];
        if let Some((w, h)) = params.image_dims
            && w > 0
            && h > 0
        {
            vals.push(format!("{w}x{h}"));
        }
        tags.push(Tag::custom("image", vals));
    }
    if let Some(banner) = params.banner.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("banner", vec![banner.to_string()]));
    }
    if let Some(rules) = params.rules.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("rules", vec![rules.to_string()]));
    }

    let mut seen_cats = HashSet::new();
    for cat in params.categories {
        let cleaned = cat.trim().trim_start_matches('#');
        if !cleaned.is_empty() && seen_cats.insert(cleaned.to_ascii_lowercase()) {
            tags.push(Tag::custom("t", vec![cleaned.to_string()]));
        }
    }

    let mut seen_mods = HashSet::new();
    for mod_pk in params.moderators {
        let trimmed = mod_pk.trim();
        if let Ok(pk) = PublicKey::parse(trimmed) {
            let hex = pk.to_hex();
            if seen_mods.insert(hex.clone()) {
                tags.push(Tag::custom(
                    "p",
                    vec![hex, String::new(), "moderator".to_string()],
                ));
            }
        }
    }

    let mut seen_relays = HashSet::new();
    for relay in params.relays {
        let trimmed = relay.url.trim().trim_end_matches('/');
        if let Ok(url) = RelayUrl::parse(trimmed) {
            let url_str = url.to_string();
            if seen_relays.insert((url_str.to_ascii_lowercase(), relay.marker)) {
                let mut vals = vec![url_str];
                if let Some(marker) = relay.marker {
                    vals.push(marker.as_str().to_string());
                }
                tags.push(Tag::custom("relay", vals));
            }
        }
    }

    tags
}

/// Build tags for addressable community member lists (`34551`/`34552`/`34553`).
pub fn build_members_list_tags(
    d_tag: &str,
    community_a_tag: &str,
    member_pubkeys: &[String],
) -> Vec<Tag> {
    let mut tags = vec![
        Tag::identifier(d_tag),
        Tag::custom("a", vec![community_a_tag.to_string()]),
    ];
    let mut seen = HashSet::new();
    for raw in member_pubkeys {
        if let Ok(pk) = PublicKey::parse(raw.trim()) {
            let hex = pk.to_hex();
            if seen.insert(hex) {
                tags.push(Tag::public_key(pk));
            }
        }
    }
    tags
}

/// Build tags for a kind `34554` pinned posts list.
pub fn build_pinned_posts_tags(
    d_tag: &str,
    community_a_tag: &str,
    post_ids: &[String],
) -> Vec<Tag> {
    let mut tags = vec![
        Tag::identifier(d_tag),
        Tag::custom("a", vec![community_a_tag.to_string()]),
    ];
    let mut seen = HashSet::new();
    for raw in post_ids {
        if let Ok(eid) = EventId::from_hex(raw.trim()) {
            let hex = eid.to_hex();
            if seen.insert(hex) {
                tags.push(Tag::event(eid));
            }
        }
    }
    tags
}

/// Build tags for kind `4553` leave request.
pub fn build_leave_request_tags(
    community_a_tag: &str,
    owner_pubkey: PublicKey,
    relay_hint: Option<&str>,
) -> Vec<Tag> {
    let mut a_vals = vec![community_a_tag.to_string()];
    if let Some(hint) = relay_hint.map(str::trim).filter(|s| !s.is_empty()) {
        a_vals.push(hint.to_string());
    }
    vec![Tag::custom("a", a_vals), Tag::public_key(owner_pubkey)]
}

/// Build tags for kind `4554` close-report resolution.
pub fn build_close_report_tags(
    community_a_tag: &str,
    report_event_id: EventId,
    reporter_pubkey: Option<PublicKey>,
) -> Vec<Tag> {
    let mut tags = vec![
        Tag::custom("a", vec![community_a_tag.to_string()]),
        Tag::event(report_event_id),
    ];
    if let Some(pk) = reporter_pubkey {
        tags.push(Tag::public_key(pk));
    }
    tags
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::key::Keys;

    #[test]
    fn community_definition_roundtrip_preserves_relays_categories_and_dims() {
        let owner = Keys::generate();
        let mod_keys = Keys::generate();
        let params = CommunityDefinitionParams {
            identifier: "rust-devs",
            name: "Rust Developers",
            description: Some("Systems programming on Nostr"),
            image: Some("https://cdn.example/icon.png"),
            image_dims: Some((512, 512)),
            banner: Some("https://cdn.example/banner.jpg"),
            rules: Some("Be excellent to each other."),
            categories: &["rust".to_string(), "#nostr".to_string(), "Rust".to_string()],
            moderators: &[mod_keys.public_key().to_hex().to_uppercase()],
            relays: &[
                CommunityRelay {
                    url: "wss://relay.author.example".to_string(),
                    marker: Some(CommunityRelayMarker::Author),
                },
                CommunityRelay {
                    url: "wss://relay.req.example".to_string(),
                    marker: Some(CommunityRelayMarker::Requests),
                },
                CommunityRelay {
                    url: "wss://relay.app.example".to_string(),
                    marker: Some(CommunityRelayMarker::Approvals),
                },
                CommunityRelay {
                    url: "wss://relay.general.example".to_string(),
                    marker: None,
                },
            ],
        };
        let tags = build_community_definition_tags(&params);
        let ev = EventBuilder::new(Kind::Custom(KIND_COMMUNITY_DEFINITION), "")
            .tags(tags)
            .finalize(&owner)
            .unwrap();
        let parsed = parse_community_definition(&ev).expect("parses 34550");
        assert_eq!(parsed.d_tag, "rust-devs");
        assert_eq!(parsed.display_name(), "Rust Developers");
        assert_eq!(parsed.image_dims, Some((512, 512)));
        assert_eq!(parsed.banner.as_deref(), Some("https://cdn.example/banner.jpg"));
        assert_eq!(parsed.categories, vec!["rust", "nostr"]);
        assert!(parsed.is_owner(&owner.public_key().to_hex()));
        assert!(parsed.can_moderate(&mod_keys.public_key().to_hex().to_uppercase()));
        assert_eq!(
            parsed.relays_for(Some(CommunityRelayMarker::Requests)),
            vec![
                "wss://relay.req.example".to_string(),
                "wss://relay.general.example".to_string()
            ]
        );
        assert_eq!(
            parsed.relays_for(Some(CommunityRelayMarker::Approvals)),
            vec![
                "wss://relay.app.example".to_string(),
                "wss://relay.general.example".to_string()
            ]
        );
    }

    #[test]
    fn kind_34551_discriminates_approved_members_from_nip9b_rules() {
        let owner = Keys::generate();
        let alice = Keys::generate();
        let bob = Keys::generate();
        let coord = format!("34550:{}:rust", owner.public_key().to_hex());

        // Plain Approved Members list
        let members_ev = EventBuilder::new(Kind::Custom(KIND_APPROVED_MEMBERS), "")
            .tags(build_members_list_tags(
                "rust",
                &coord,
                &[alice.public_key().to_hex(), bob.public_key().to_hex()],
            ))
            .finalize(&owner)
            .unwrap();
        match parse_kind_34551(&members_ev).unwrap() {
            Kind34551Payload::ApprovedMembers(list) => {
                assert_eq!(list.pubkeys.len(), 2);
                assert_eq!(list.community_a_tag.as_deref(), Some(coord.as_str()));
            }
            Kind34551Payload::StructuredRules(_) => panic!("expected ApprovedMembers"),
        }

        // NIP-9B structured rules event
        let rules_ev = EventBuilder::new(Kind::Custom(KIND_APPROVED_MEMBERS), "Short posts only")
            .tags(vec![
                Tag::identifier("rust"),
                Tag::custom("a", vec![coord.clone()]),
                Tag::custom("k", vec!["1111"]),
                Tag::custom("k", vec!["1"]),
                Tag::custom("max_event_size", vec!["500"]),
                Tag::custom("wot", vec!["2"]),
                Tag::custom("p", vec![bob.public_key().to_hex(), "deny".to_string()]),
            ])
            .finalize(&owner)
            .unwrap();
        match parse_kind_34551(&rules_ev).unwrap() {
            Kind34551Payload::StructuredRules(rules) => {
                assert_eq!(rules.allowed_kinds, vec![1111, 1]);
                assert_eq!(rules.max_event_size, Some(500));
                assert_eq!(rules.wot_min_depth, Some(2));
                assert_eq!(rules.denied_pubkeys, vec![bob.public_key().to_hex()]);
                let warnings =
                    validate_draft_against_rules(&rules, &bob.public_key().to_hex(), 30023, 800);
                assert_eq!(warnings.len(), 3);
                let ok_warnings =
                    validate_draft_against_rules(&rules, &alice.public_key().to_hex(), 1111, 100);
                assert!(ok_warnings.is_empty());
            }
            Kind34551Payload::ApprovedMembers(_) => panic!("expected StructuredRules"),
        }
    }

    #[test]
    fn cross_posted_and_mention_tagged_posts_parse_accurately() {
        let owner = Keys::generate();
        let author = Keys::generate();
        let coord_a = format!("34550:{}:alpha", owner.public_key().to_hex());
        let coord_b = format!("34550:{}:beta", owner.public_key().to_hex());
        let quoted_id = EventId::from_byte_array([0x22; 32]).to_hex();

        let post = EventBuilder::new(Kind::TextNote, "Cross-posted note with mention")
            .tags(vec![
                Tag::custom("a", vec![coord_a.clone()]),
                Tag::custom("a", vec![coord_b.clone()]),
                Tag::custom("e", vec![quoted_id, "".to_string(), "mention".to_string()]),
            ])
            .finalize(&author)
            .unwrap();

        let parsed_a = parse_community_post(&post, &coord_a).expect("matches alpha");
        let parsed_b = parse_community_post(&post, &coord_b).expect("matches beta");
        assert!(parsed_a.is_top_level, "mention e-tag must not make post a reply");
        assert!(parsed_b.is_top_level);
    }

    #[test]
    fn approval_recovers_verified_embedded_post_and_rejects_forged_json() {
        let owner = Keys::generate();
        let author = Keys::generate();
        let coord = format!("34550:{}:rust", owner.public_key().to_hex());
        let orig = EventBuilder::new(Kind::Comment, "Embedded post")
            .tags(vec![
                Tag::custom("A", vec![coord.clone()]),
                Tag::custom("a", vec![coord.clone()]),
            ])
            .finalize(&author)
            .unwrap();

        let good_approval = EventBuilder::new(
            Kind::Custom(KIND_APPROVAL),
            serde_json::to_string(&orig).unwrap(),
        )
        .tags(vec![
            Tag::custom("a", vec![coord.clone()]),
            Tag::event(orig.id),
        ])
        .finalize(&owner)
        .unwrap();
        let parsed = parse_approval(&good_approval).unwrap();
        assert_eq!(
            parsed.embedded_event.as_ref().map(|e| e.id),
            Some(orig.id)
        );

        // Mismatched e-tag ID must not recover embedded event
        let wrong_id = EventId::from_byte_array([0x99; 32]);
        let bad_approval = EventBuilder::new(
            Kind::Custom(KIND_APPROVAL),
            serde_json::to_string(&orig).unwrap(),
        )
        .tags(vec![
            Tag::custom("a", vec![coord]),
            Tag::event(wrong_id),
        ])
        .finalize(&owner)
        .unwrap();
        let parsed_bad = parse_approval(&bad_approval).unwrap();
        assert!(parsed_bad.embedded_event.is_none());
    }

    #[test]
    fn pinned_posts_reports_and_close_reports_parse() {
        let owner = Keys::generate();
        let reporter = Keys::generate();
        let coord = format!("34550:{}:rust", owner.public_key().to_hex());
        let p1 = EventId::from_byte_array([0x11; 32]).to_hex();
        let p2 = EventId::from_byte_array([0x22; 32]).to_hex();

        let pins_ev = EventBuilder::new(Kind::Custom(KIND_PINNED_POSTS), "")
            .tags(build_pinned_posts_tags("rust", &coord, &[p1.clone(), p2.clone(), p1.clone()]))
            .finalize(&owner)
            .unwrap();
        assert_eq!(parse_pinned_posts(&pins_ev), vec![p1.clone(), p2]);

        let report_ev = EventBuilder::new(Kind::Custom(KIND_REPORT), "Spam link")
            .tags(vec![
                Tag::custom("a", vec![coord.clone()]),
                Tag::custom("e", vec![p1.clone(), "spam".to_string()]),
                Tag::public_key(owner.public_key()),
            ])
            .finalize(&reporter)
            .unwrap();
        let report = parse_community_report(&report_ev).unwrap();
        assert_eq!(report.community_a_tag, coord);
        assert_eq!(report.target_event_id.as_deref(), Some(p1.as_str()));
        assert_eq!(report.report_type, "spam");
        assert_eq!(report.reason.as_deref(), Some("Spam link"));

        let close_ev = EventBuilder::new(Kind::Custom(KIND_CLOSE_REPORT), "Handled")
            .tags(build_close_report_tags(
                &coord,
                report_ev.id,
                Some(reporter.public_key()),
            ))
            .finalize(&owner)
            .unwrap();
        let closed = parse_close_report(&close_ev).unwrap();
        assert_eq!(closed.report_id, report_ev.id.to_hex());
        assert_eq!(closed.reason.as_deref(), Some("Handled"));
    }
}
