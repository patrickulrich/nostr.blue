//! NIP-34: Git Stuff, NIP-C0: Code Snippets & Companion Code Protocol Models
//!
//! Types and utilities for decentralized Git hosting, pull requests, patches,
//! repository state, issues, discussions, releases (NIP-82 + legacy), Kanban
//! boards (draft NIP-100), bounties, reviews, labels (NIP-32), and code snippets
//! on Nostr. Uses `nostr` 0.45's built-in NIP-34 / NIP-C0 / NIP-22 types with
//! tolerant multi-tag parsing and clean-room interop safeguards.

use nostrblue_protocol::CompactSortExt;
use crate::utils::format::format_npub_short;
use nostr_sdk::prelude::*;
use std::collections::{BTreeMap, HashMap};

/// Error type for NIP-34 / NIP-C0 operations
pub type Nip34Error = nostr::error::Error;

/// NIP-32 label namespace used for structured NIP-22 PR reviews.
pub const REVIEW_LABEL_NAMESPACE: &str = "nostr.git.review";

/// Helper to push a deduplicated non-empty string into a Vec.
fn push_unique(vec: &mut Vec<String>, val: String) {
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return;
    }
    if !vec.iter().any(|existing| existing == trimmed) {
        vec.push(trimmed.to_string());
    }
}

/// Normalize a NIP-34 `d` repo identifier (strips accidental `<64-hex>/` prefixes).
pub fn normalize_repo_identifier(raw_d: &str, name_fallback: Option<&str>) -> String {
    let trimmed = raw_d.trim();
    if trimmed.is_empty() {
        return name_fallback.unwrap_or("").trim().to_string();
    }
    if let Some((prefix, rest)) = trimmed.split_once('/') {
        if prefix.len() == 64 && prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
            let cleaned = rest.trim_matches('/');
            if !cleaned.is_empty() {
                return cleaned.to_string();
            }
        }
        if let Some(name) = name_fallback.map(str::trim).filter(|n| !n.is_empty() && !n.contains('/')) {
            return name.to_string();
        }
        if let Some(leaf) = trimmed.rsplit('/').find(|s| !s.is_empty()) {
            return leaf.to_string();
        }
    }
    trimmed.to_string()
}

/// Returns `true` if a clone URL uses the Hashtree (`htree://`) scheme.
pub fn is_hashtree_clone_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("htree://")
        || lower.starts_with("https://htree://")
        || lower.starts_with("http://htree://")
}

/// Returns `true` if `url` is a bare host with no `/owner/repo` path.
pub fn is_host_only_clone_url(url: &str) -> bool {
    let raw = url.trim();
    if raw.is_empty() {
        return true;
    }
    if let Some(rest) = raw.strip_prefix("git@") {
        let path = rest.split_once(':').map(|(_, p)| p).unwrap_or("");
        return path.trim_matches('/').is_empty();
    }
    let with_proto = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    match url::Url::parse(&with_proto) {
        Ok(u) => u.path().trim_matches('/').is_empty(),
        Err(_) => false,
    }
}

/// Returns `true` if a single clone URL is unusable for remote clients (host-only,
/// localhost, loopback, RFC1918 private LAN, `.local`, or malformed).
pub fn is_unusable_clone_url(url: &str) -> bool {
    let raw = url.trim();
    if raw.is_empty() || is_host_only_clone_url(raw) {
        return true;
    }
    if is_hashtree_clone_url(raw) {
        return false;
    }
    let lower = raw.to_ascii_lowercase();
    if lower.contains("localhost")
        || lower.contains("127.0.0.1")
        || lower.contains("[::1]")
        || lower.contains("0.0.0.0")
    {
        return true;
    }
    if let Some(rest) = raw.strip_prefix("git@") {
        let host = rest.split_once(':').map(|(h, _)| h).unwrap_or("");
        return crate::services::git_hosting::relay_routing::is_private_or_local_host(host);
    }
    let with_proto = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    match url::Url::parse(&with_proto) {
        Ok(u) => u
            .host_str()
            .is_none_or(crate::services::git_hosting::relay_routing::is_private_or_local_host),
        Err(_) => true,
    }
}

/// Parse truthy boolean string flags used in NIP-34 extension tags.
fn parse_truthy(val: &str) -> bool {
    matches!(val.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes")
}

/// Issue/PR status derived from status events (Kind 1630-1633)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IssueStatus {
    #[default]
    Open,
    Applied,
    Closed,
    Draft,
}
impl IssueStatus {
    /// Get status from a Kind value
    pub fn from_kind(kind: Kind) -> Option<Self> {
        match kind {
            Kind::GitStatusOpen => Some(Self::Open),
            Kind::GitStatusApplied => Some(Self::Applied),
            Kind::GitStatusClosed => Some(Self::Closed),
            Kind::GitStatusDraft => Some(Self::Draft),
            _ => None,
        }
    }
    /// Get the Kind for this status
    #[allow(clippy::wrong_self_convention)]
    pub fn to_kind(&self) -> Kind {
        match self {
            Self::Open => Kind::GitStatusOpen,
            Self::Applied => Kind::GitStatusApplied,
            Self::Closed => Kind::GitStatusClosed,
            Self::Draft => Kind::GitStatusDraft,
        }
    }
    /// Human-readable label
    pub fn label(&self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Applied => "Applied",
            Self::Closed => "Closed",
            Self::Draft => "Draft",
        }
    }
    /// Tailwind background color class for status indicators
    pub fn bg_class(&self) -> &'static str {
        match self {
            Self::Open => "bg-emerald-500",
            Self::Applied => "bg-purple-500",
            Self::Closed => "bg-destructive",
            Self::Draft => "bg-muted-foreground",
        }
    }
}

/// Typed external link entry from NIP-34 `link` tags (`["link", type, url, label?]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoLink {
    pub link_type: String,
    pub url: String,
    pub label: Option<String>,
}

/// Repository parsed from a Kind 30617 event
#[derive(Debug, Clone, PartialEq)]
pub struct Repository {
    /// Repository identifier (d-tag)
    pub id: String,
    /// Human-readable project name
    pub name: Option<String>,
    /// Brief description
    pub description: Option<String>,
    /// Web URLs for the project
    pub web: Vec<String>,
    /// Git clone URLs (HTTPS, SCP SSH, nostr://, htree://)
    pub clone: Vec<String>,
    /// Relays that monitor this repo
    pub relays: Vec<String>,
    /// Maintainer pubkeys (hex)
    pub maintainers: Vec<String>,
    /// Earliest unique commit (for fork identification)
    pub euc: Option<String>,
    /// Event ID (hex)
    pub event_id: String,
    /// Author pubkey (hex)
    pub pubkey: String,
    /// NIP-19 naddr for this repo (with relay hints when present)
    pub naddr: String,
    /// Created timestamp
    pub created_at: u64,
    pub star_count: u32,
    pub issue_count: u32,
    pub pr_count: u32,
    /// Forked from this repository event ID or upstream URL (`e` fork tag / `forkedFrom`)
    pub fork_of: Option<String>,
    /// Upstream forge source URL (`source` tag — separate from `clone[]` and `fork_of`)
    pub source: Option<String>,
    /// Visibility extension (`public-read`, default `true`)
    pub public_read: bool,
    /// Write visibility extension (`public-write`, default `false`)
    pub public_write: bool,
    /// Soft-delete tombstone (`deleted=true` / `status=deleted` / JSON content)
    pub deleted: bool,
    /// Archived flag (`archived=true` / `status=archived`)
    pub archived: bool,
    /// Optional repository logo/avatar URL (`image` tag, validated http(s))
    pub image: Option<String>,
    /// Typed external links (`link` tags)
    pub links: Vec<RepoLink>,
    /// Required number of approvals before merge (0 = no requirement)
    pub required_approvals: u32,
    /// Repository topics/tags (lowercased from `t` tags)
    pub topics: Vec<String>,
    /// Zap split configuration: (pubkey_hex, relay, weight)
    pub zap_splits: Vec<(String, String, u32)>,
    /// Milestones parsed from milestone tags
    pub milestones: Vec<crate::services::git_hosting::milestones::Milestone>,
    /// Raw tags preserved verbatim so Settings Save never drops unknown tags
    pub raw_tags: Vec<Vec<String>>,
}
impl Repository {
    /// Parse a Repository from a Kind 30617 event (multi-tag & interop-tolerant).
    pub fn from_event(event: &Event) -> Option<Self> {
        if event.kind != Kind::GitRepoAnnouncement {
            return None;
        }
        let mut raw_id: Option<String> = None;
        let mut name: Option<String> = None;
        let mut description: Option<String> = None;
        let mut web = Vec::new();
        let mut clone = Vec::new();
        let mut relays = Vec::new();
        let mut maintainers = Vec::new();
        let mut euc = None;
        let mut fork_of = None;
        let mut source = None;
        let mut public_read = true;
        let mut public_write = false;
        let mut deleted = false;
        let mut archived = false;
        let mut image = None;
        let mut links = Vec::new();
        let mut required_approvals = 0u32;
        let mut topics = Vec::new();
        let mut zap_splits = Vec::new();
        let mut milestone_tags: Vec<Vec<String>> = Vec::new();
        let mut raw_tags: Vec<Vec<String>> = Vec::new();

        for tag in event.tags.iter() {
            let tag_vec: Vec<String> = tag.as_slice().iter().map(|s| s.to_string()).collect();
            if tag_vec.is_empty() {
                continue;
            }
            raw_tags.push(tag_vec.clone());

            let kind_str = tag_vec[0].as_str();
            match kind_str {
                "d" => {
                    if let Some(d) = tag_vec.get(1) {
                        raw_id = Some(d.clone());
                    }
                }
                "name" => {
                    if let Some(n) = tag_vec.get(1).filter(|s| !s.trim().is_empty()) {
                        name = Some(n.clone());
                    }
                }
                "description" => {
                    if let Some(d) = tag_vec.get(1) {
                        description = Some(d.clone());
                    }
                }
                "web" => {
                    for val in tag_vec.iter().skip(1) {
                        push_unique(&mut web, val.clone());
                    }
                }
                "clone" => {
                    for val in tag_vec.iter().skip(1) {
                        push_unique(&mut clone, val.clone());
                    }
                }
                "relays" | "relay" => {
                    for raw in tag_vec.iter().skip(1) {
                        for part in raw.split(',') {
                            let p = part.trim();
                            if p.is_empty() {
                                continue;
                            }
                            let normalized = if p.starts_with("wss://") || p.starts_with("ws://") {
                                p.to_string()
                            } else if let Some(rest) = p.strip_prefix("https://") {
                                format!("wss://{rest}")
                            } else if let Some(rest) = p.strip_prefix("http://") {
                                format!("ws://{rest}")
                            } else {
                                format!("wss://{p}")
                            };
                            push_unique(&mut relays, normalized);
                        }
                    }
                }
                "maintainers" => {
                    for val in tag_vec.iter().skip(1) {
                        if let Ok(pk) = PublicKey::parse(val.trim()) {
                            push_unique(&mut maintainers, pk.to_hex());
                        }
                    }
                }
                "r" => {
                    if tag_vec.get(2).map(|s| s.as_str()) == Some("euc")
                        && let Some(hash) = tag_vec.get(1).filter(|s| !s.trim().is_empty())
                    {
                        euc = Some(hash.trim().to_string());
                    }
                }
                "e" => {
                    // Accept both standard index-3 ("fork") and legacy index-4 ("fork").
                    let is_fork = tag_vec.get(3).map(|s| s.as_str()) == Some("fork")
                        || tag_vec.get(4).map(|s| s.as_str()) == Some("fork");
                    if is_fork && let Some(id_val) = tag_vec.get(1) {
                        fork_of = Some(id_val.clone());
                    }
                }
                "forkedFrom" | "u" => {
                    if fork_of.is_none()
                        && let Some(val) = tag_vec.get(1).filter(|s| !s.trim().is_empty())
                    {
                        fork_of = Some(val.trim().to_string());
                    }
                }
                "source" => {
                    if let Some(val) = tag_vec.get(1).filter(|s| !s.trim().is_empty()) {
                        source = Some(val.trim().to_string());
                    }
                }
                "public-read" => {
                    if let Some(val) = tag_vec.get(1) {
                        public_read = !matches!(
                            val.trim().to_ascii_lowercase().as_str(),
                            "false" | "0" | "no"
                        );
                    }
                }
                "public-write" => {
                    if let Some(val) = tag_vec.get(1) {
                        public_write = parse_truthy(val);
                    }
                }
                "deleted" => {
                    let val = tag_vec.get(1).map(String::as_str).unwrap_or("true");
                    if parse_truthy(val) {
                        deleted = true;
                    }
                }
                "archived" => {
                    let val = tag_vec.get(1).map(String::as_str).unwrap_or("true");
                    if parse_truthy(val) {
                        archived = true;
                    }
                }
                "status" => {
                    if let Some(val) = tag_vec.get(1) {
                        match val.trim().to_ascii_lowercase().as_str() {
                            "deleted" => deleted = true,
                            "archived" => archived = true,
                            _ => {}
                        }
                    }
                }
                "image" => {
                    if let Some(val) = tag_vec.get(1) {
                        let u = val.trim();
                        if u.starts_with("https://") || u.starts_with("http://") {
                            image = Some(u.to_string());
                        }
                    }
                }
                "link" => {
                    if tag_vec.len() >= 3 {
                        let url_str = tag_vec[2].trim();
                        if url_str.starts_with("https://") || url_str.starts_with("http://") {
                            links.push(RepoLink {
                                link_type: tag_vec[1].trim().to_ascii_lowercase(),
                                url: url_str.to_string(),
                                label: tag_vec
                                    .get(3)
                                    .map(|s| s.trim().to_string())
                                    .filter(|s| !s.is_empty()),
                            });
                        }
                    }
                }
                "milestone" if tag_vec.len() >= 3 => {
                    milestone_tags.push(tag_vec);
                }
                "required-approvals" => {
                    if let Some(val) = tag_vec.get(1) {
                        required_approvals = val.parse().unwrap_or(0);
                    }
                }
                "zap" => {
                    // Standard NIP-57 4-element ["zap", pubkey, relay, weight],
                    // plus tolerant 3-element fallback ["zap", pubkey, weight].
                    if tag_vec.len() >= 4 {
                        let pk = tag_vec[1].clone();
                        let relay = tag_vec[2].clone();
                        let weight = tag_vec[3].parse::<u32>().unwrap_or(0);
                        if weight > 0 {
                            zap_splits.push((pk, relay, weight));
                        }
                    } else if tag_vec.len() == 3 {
                        let pk = tag_vec[1].clone();
                        let weight = tag_vec[2].parse::<u32>().unwrap_or(0);
                        if weight > 0 {
                            zap_splits.push((pk, String::new(), weight));
                        }
                    }
                }
                "t" => {
                    if let Some(t) = tag_vec.get(1) {
                        let lowered = t.trim().to_ascii_lowercase();
                        push_unique(&mut topics, lowered);
                    }
                }
                _ => {}
            }
        }

        // Honor JSON soft-delete/archive tombstones in event.content as well.
        let content_trimmed = event.content.trim();
        if content_trimmed.starts_with('{')
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(content_trimmed)
        {
            if val.get("deleted").and_then(|v| v.as_bool()) == Some(true) {
                deleted = true;
            }
            if val.get("archived").and_then(|v| v.as_bool()) == Some(true) {
                archived = true;
            }
        }

        let raw_id = raw_id.or_else(|| name.clone())?;
        let id = normalize_repo_identifier(&raw_id, name.as_deref());
        if id.is_empty() {
            return None;
        }

        let milestones =
            crate::services::git_hosting::milestones::parse_milestones(&milestone_tags);
        let coordinate = Coordinate::new(Kind::GitRepoAnnouncement, event.pubkey).identifier(&id);
        let relay_hints: Vec<RelayUrl> = relays
            .iter()
            .filter_map(|r| RelayUrl::parse(r).ok())
            .take(5)
            .collect();
        let naddr = Nip19Coordinate::new(coordinate, relay_hints)
            .to_bech32()
            .unwrap_or_default();

        Some(Self {
            id,
            name,
            description,
            web,
            clone,
            relays,
            maintainers,
            euc,
            event_id: event.id.to_hex(),
            pubkey: event.pubkey.to_hex(),
            naddr,
            created_at: event.created_at.as_secs(),
            star_count: 0,
            issue_count: 0,
            pr_count: 0,
            fork_of,
            source,
            public_read,
            public_write,
            deleted,
            archived,
            image,
            links,
            required_approvals,
            topics,
            zap_splits,
            milestones,
            raw_tags,
        })
    }

    /// True if this repo has been soft-deleted or archived.
    pub fn is_deleted_or_archived(&self) -> bool {
        self.deleted || self.archived
    }

    /// True when the announcement lists clone URLs and every single one is
    /// unusable (localhost, private LAN, `.local`, or host-only).
    pub fn has_unusable_clones_only(&self) -> bool {
        !self.clone.is_empty() && self.clone.iter().all(|u| is_unusable_clone_url(u))
    }

    /// Get display name (name or id)
    pub fn display_name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }
    /// Extract GRASP server domains appearing in both `clone` and `relays` tags,
    /// filtering out centralized non-CORS forges and private/local hosts.
    pub fn extract_grasp_domains(&self) -> Vec<String> {
        use ::url::Url;
        use std::collections::HashSet;
        let relay_domains: HashSet<String> = self
            .relays
            .iter()
            .filter_map(|r| Url::parse(r).ok())
            .filter_map(|u| u.domain().map(|d| d.to_ascii_lowercase()))
            .collect();
        self.clone
            .iter()
            .filter_map(|url| Url::parse(url).ok())
            .filter_map(|u| u.domain().map(|d| d.to_ascii_lowercase()))
            .filter(|domain| {
                relay_domains.contains(domain)
                    && crate::stores::grasp_servers::is_valid_grasp_domain(domain)
            })
            .collect()
    }
}

/// NIP-34 Repository State (Kind 30618) — branches, tags, and HEAD ref.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoState {
    pub id: String,
    pub pubkey: String,
    pub head_branch: Option<String>,
    pub branches: BTreeMap<String, String>,
    pub tags: BTreeMap<String, String>,
    pub event_id: String,
    pub created_at: u64,
}

impl RepoState {
    pub fn from_event(event: &Event) -> Option<Self> {
        if event.kind != Kind::RepoState {
            return None;
        }
        let mut id = None;
        let mut head_branch = None;
        let mut branches = BTreeMap::new();
        let mut tags = BTreeMap::new();

        for tag in event.tags.iter() {
            if let Ok(nip34) = Nip34Tag::try_from(tag) {
                match nip34 {
                    Nip34Tag::Head(b) => head_branch = Some(b),
                    Nip34Tag::RefHead { branch, commit } => {
                        branches.insert(branch, commit.to_string());
                    }
                    Nip34Tag::RefTag { name, commit } => {
                        tags.insert(name, commit.to_string());
                    }
                    _ => {}
                }
            }
            let slice = tag.as_slice();
            if slice.len() >= 2 {
                match slice[0].as_str() {
                    "d" => id = Some(slice[1].clone()),
                    "HEAD" if head_branch.is_none() => {
                        if let Some(b) = slice[1].strip_prefix("ref: refs/heads/") {
                            let b = b.trim();
                            let valid_ref = !b.is_empty()
                                && !b.starts_with('-')
                                && !b.contains("..")
                                && !b.bytes().any(|c| {
                                    c.is_ascii_control()
                                        || c.is_ascii_whitespace()
                                        || matches!(c, b'"' | b'\'' | b'<' | b'>' | b'\\')
                                });
                            if valid_ref {
                                head_branch = Some(b.to_string());
                            }
                        }
                    }
                    k if k.starts_with("refs/heads/") => {
                        let branch = k.trim_start_matches("refs/heads/").to_string();
                        if !branch.is_empty() && !slice[1].is_empty() {
                            branches.entry(branch).or_insert_with(|| slice[1].clone());
                        }
                    }
                    k if k.starts_with("refs/tags/") => {
                        let name = k.trim_start_matches("refs/tags/").to_string();
                        if !name.is_empty() && !slice[1].is_empty() {
                            tags.entry(name).or_insert_with(|| slice[1].clone());
                        }
                    }
                    _ => {}
                }
            }
        }

        let id = id?;
        Some(Self {
            id,
            pubkey: event.pubkey.to_hex(),
            head_branch,
            branches,
            tags,
            event_id: event.id.to_hex(),
            created_at: event.created_at.as_secs(),
        })
    }

    /// Ordered branch names with `head_branch` first when present.
    pub fn ordered_branches(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(self.branches.len());
        if let Some(ref head) = self.head_branch
            && self.branches.contains_key(head)
        {
            out.push(head.clone());
        }
        for name in self.branches.keys() {
            if self.head_branch.as_deref() != Some(name.as_str()) {
                out.push(name.clone());
            }
        }
        out
    }
}

/// Issue parsed from a Kind 1621 event
#[derive(Debug, Clone, PartialEq)]
pub struct Issue {
    /// Repository naddr this issue belongs to
    pub repository_naddr: String,
    /// Issue content (markdown)
    pub content: String,
    /// Subject/title
    pub subject: Option<String>,
    /// Earliest unique commit (`r` tag)
    pub euc: Option<String>,
    /// Labels (from `t` tags, lowercased, plus NIP-32 `1985` overlays)
    pub labels: Vec<String>,
    /// Assignee pubkeys (hex, from `p` tags)
    pub assignees: Vec<String>,
    /// Event ID (hex)
    pub event_id: String,
    /// Author pubkey (hex)
    pub pubkey: String,
    /// Created timestamp
    pub created_at: u64,
    /// Status (derived from status events)
    pub status: IssueStatus,
    /// Comment count
    pub comment_count: u32,
}
impl Issue {
    /// Parse an Issue from a Kind 1621 event
    pub fn from_event(event: &Event) -> Option<Self> {
        if event.kind != Kind::GitIssue {
            return None;
        }
        let mut repository = None;
        let mut subject = None;
        let mut euc = None;
        let mut labels = Vec::new();
        let mut raw_p_tags: Vec<String> = Vec::new();
        for tag in event.tags.iter() {
            if let Ok(Nip01Tag::Coordinate { coordinate, .. }) = Nip01Tag::try_from(tag)
                && coordinate.kind == Kind::GitRepoAnnouncement
            {
                repository = Some(coordinate.clone());
            } else if let Ok(Nip01Tag::PublicKey { public_key, .. }) = Nip01Tag::try_from(tag) {
                raw_p_tags.push(public_key.to_hex());
            }
            match tag.kind() {
                "subject" => {
                    if let Some(s) = tag.content() {
                        subject = Some(s.to_string());
                    }
                }
                "r" => {
                    if euc.is_none()
                        && let Some(r) = tag.content().filter(|s| !s.trim().is_empty())
                    {
                        euc = Some(r.trim().to_string());
                    }
                }
                "t" => {
                    if let Some(t) = tag.content() {
                        push_unique(&mut labels, t.to_ascii_lowercase());
                    }
                }
                _ => {}
            }
        }
        let repository = repository?;
        let owner_hex = repository.public_key.to_hex();
        // Strip ONE occurrence of the repo owner routing `p` tag so an owner who
        // is explicitly assigned (tagged twice) remains in `assignees`.
        let mut skipped_owner_routing = false;
        let mut assignees = Vec::new();
        for pk in raw_p_tags {
            if !skipped_owner_routing && pk == owner_hex {
                skipped_owner_routing = true;
                continue;
            }
            push_unique(&mut assignees, pk);
        }
        let repository_naddr = Nip19Coordinate::new(repository, vec![])
            .to_bech32()
            .unwrap_or_default();
        Some(Self {
            repository_naddr,
            content: event.content.clone(),
            subject,
            euc,
            labels,
            assignees,
            event_id: event.id.to_hex(),
            pubkey: event.pubkey.to_hex(),
            created_at: event.created_at.as_secs(),
            status: IssueStatus::Open,
            comment_count: 0,
        })
    }
    /// Get display title (subject or truncated content)
    pub fn display_title(&self) -> String {
        if let Some(subject) = self.subject.as_deref().filter(|s| !s.trim().is_empty()) {
            subject.to_string()
        } else {
            let first_line = self.content.lines().next().unwrap_or("Untitled Issue");
            if first_line.chars().count() > 80 {
                format!("{}...", first_line.chars().take(77).collect::<String>())
            } else if first_line.trim().is_empty() {
                "Untitled Issue".to_string()
            } else {
                first_line.to_string()
            }
        }
    }
    /// Format author identity as short bech32 `npub1...`.
    pub fn pubkey_display(&self) -> String {
        format_npub_short(&self.pubkey)
    }
    /// Get short event ID for display
    pub fn event_id_short(&self) -> String {
        self.event_id.chars().take(8).collect()
    }
}

/// Pull Request parsed from EITHER Kind 1617 (NIP-34 Patch) OR Kind 1618 (NIP-34 Pull Request).
#[derive(Debug, Clone, PartialEq)]
pub struct PullRequest {
    /// Repository naddr this PR belongs to
    pub repository_naddr: String,
    /// Event kind (`1617` patch or `1618` branch-based PR)
    pub kind: u16,
    /// Optional explicit subject (`subject` tag on Kind 1618 / cover letters)
    pub subject: Option<String>,
    /// Patch content or PR markdown description
    pub content: String,
    /// Commit hash (`commit` on 1617 or tip `c` on 1618 / latest 1619 update)
    pub commit: Option<String>,
    /// Parent commit / merge-base hash (`parent-commit` on 1617 or `merge-base` on 1618/1619)
    pub parent_commit: Option<String>,
    /// Earliest unique commit (`r` tag)
    pub euc: Option<String>,
    /// Labels (lowercased from `t` tags + NIP-32 `1985` overlays)
    pub labels: Vec<String>,
    /// Whether this is a cover letter (`1617`) or markdown description (`1618`)
    pub is_cover_letter: bool,
    /// Event ID (hex)
    pub event_id: String,
    /// Author pubkey (hex)
    pub pubkey: String,
    /// Created timestamp
    pub created_at: u64,
    /// Timestamp of latest Kind 1619 update applied (if any)
    pub updated_at: Option<u64>,
    /// Status (derived from Kind 1630-1633 status events)
    pub status: IssueStatus,
    /// Comment count
    pub comment_count: u32,
    /// Event IDs of issues this PR closes
    pub linked_issues: Vec<String>,
    /// Source branch name (`branch-name` or `branch`)
    pub branch_name: Option<String>,
    /// Clone URLs for this PR's source branch/commits
    pub clone_urls: Vec<String>,
}
impl PullRequest {
    /// True when this PR is a Kind 1618 branch-based Pull Request (rather than Kind 1617 Patch).
    pub fn is_branch_pr(&self) -> bool {
        self.kind == Kind::GitPullRequest.as_u16()
    }

    /// Parse a PullRequest from a Kind 1617 (`GitPatch`) or Kind 1618 (`GitPullRequest`) event.
    pub fn from_event(event: &Event) -> Option<Self> {
        if event.kind != Kind::GitPatch && event.kind != Kind::GitPullRequest {
            return None;
        }
        let is_branch_pr = event.kind == Kind::GitPullRequest;
        let mut repository = None;
        let mut subject = None;
        let mut commit = None;
        let mut parent_commit = None;
        let mut euc = None;
        let mut labels = Vec::new();
        let mut is_cover_letter = is_branch_pr;
        let mut linked_issues = Vec::new();
        let mut branch_name = None;
        let mut clone_urls = Vec::new();

        for tag in event.tags.iter() {
            let tag_vec = tag.as_slice();
            if tag_vec.is_empty() {
                continue;
            }
            // Accept both standard index-3 ("closes") and legacy index-4 ("closes").
            if tag_vec[0] == "e"
                && (tag_vec.get(3).map(|s| s.as_str()) == Some("closes")
                    || tag_vec.get(4).map(|s| s.as_str()) == Some("closes"))
                && let Some(id_val) = tag_vec.get(1)
            {
                push_unique(&mut linked_issues, id_val.clone());
                continue;
            }
            if let Ok(Nip01Tag::Coordinate { coordinate, .. }) = Nip01Tag::try_from(tag)
                && coordinate.kind == Kind::GitRepoAnnouncement
            {
                repository = Some(coordinate.clone());
            }
            match tag_vec[0].as_str() {
                "subject" => {
                    if let Some(s) = tag_vec.get(1).filter(|s| !s.trim().is_empty()) {
                        subject = Some(s.clone());
                    }
                }
                "c" | "commit" => {
                    if let Some(h) = tag_vec.get(1).filter(|s| !s.trim().is_empty()) {
                        commit = Some(h.trim().to_string());
                    }
                }
                "parent-commit" | "merge-base" => {
                    if let Some(h) = tag_vec.get(1).filter(|s| !s.trim().is_empty()) {
                        parent_commit = Some(h.trim().to_string());
                    }
                }
                "r" => {
                    if euc.is_none()
                        && let Some(r) = tag_vec.get(1).filter(|s| !s.trim().is_empty())
                    {
                        euc = Some(r.trim().to_string());
                    }
                }
                "clone" => {
                    for val in tag_vec.iter().skip(1) {
                        push_unique(&mut clone_urls, val.clone());
                    }
                }
                "branch-name" | "branch" => {
                    if let Some(b) = tag_vec.get(1).filter(|s| !s.trim().is_empty()) {
                        branch_name = Some(b.trim().to_string());
                    }
                }
                "t" => {
                    if let Some(t) = tag_vec.get(1) {
                        let lowered = t.trim().to_ascii_lowercase();
                        if lowered == "cover-letter" {
                            is_cover_letter = true;
                        } else if !lowered.is_empty()
                            && !matches!(lowered.as_str(), "root" | "root-revision")
                        {
                            push_unique(&mut labels, lowered);
                        }
                    }
                }
                _ => {}
            }
        }
        let repository = repository?;
        let repository_naddr = Nip19Coordinate::new(repository, vec![])
            .to_bech32()
            .unwrap_or_default();
        Some(Self {
            repository_naddr,
            kind: event.kind.as_u16(),
            subject,
            content: event.content.clone(),
            commit,
            parent_commit,
            euc,
            labels,
            is_cover_letter,
            event_id: event.id.to_hex(),
            pubkey: event.pubkey.to_hex(),
            created_at: event.created_at.as_secs(),
            updated_at: None,
            status: IssueStatus::Open,
            comment_count: 0,
            linked_issues,
            branch_name,
            clone_urls,
        })
    }

    /// Apply a newer Kind 1619 `PullRequestUpdate` onto this PR (mutating tip commit,
    /// clone URLs, and merge-base when authored by the PR author).
    pub fn apply_update(&mut self, update: &PullRequestUpdate) {
        if !update.pubkey.eq_ignore_ascii_case(&self.pubkey) {
            return;
        }
        let prev_ts = self.updated_at.unwrap_or(self.created_at);
        if update.created_at < prev_ts {
            return;
        }
        if let Some(ref c) = update.current_commit {
            self.commit = Some(c.clone());
        }
        if let Some(ref mb) = update.merge_base {
            self.parent_commit = Some(mb.clone());
        }
        if !update.clone_urls.is_empty() {
            self.clone_urls = update.clone_urls.clone();
        }
        self.updated_at = Some(update.created_at);
    }

    /// Get display title (`subject` tag, format-patch `Subject:` line, or first line).
    pub fn display_title(&self) -> String {
        if let Some(subject) = self.subject.as_deref().filter(|s| !s.trim().is_empty()) {
            return subject.to_string();
        }
        for line in self.content.lines() {
            if let Some(subject) = line.strip_prefix("Subject: ") {
                let cleaned = if let Some(idx) = subject.find(']') {
                    subject[idx + 1..].trim()
                } else {
                    subject.trim()
                };
                if !cleaned.is_empty() {
                    return cleaned.to_string();
                }
            }
        }
        let first_line = self
            .content
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("Untitled PR");
        if first_line.chars().count() > 80 {
            format!("{}...", first_line.chars().take(77).collect::<String>())
        } else {
            first_line.to_string()
        }
    }
    /// Format author identity as short bech32 `npub1...`.
    pub fn pubkey_display(&self) -> String {
        format_npub_short(&self.pubkey)
    }
    /// Get short event ID for display
    pub fn event_id_short(&self) -> String {
        self.event_id.chars().take(8).collect()
    }
}

/// NIP-34 Pull Request Update (Kind 1619)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestUpdate {
    pub pr_event_id: String,
    pub current_commit: Option<String>,
    pub merge_base: Option<String>,
    pub clone_urls: Vec<String>,
    pub event_id: String,
    pub pubkey: String,
    pub created_at: u64,
}

impl PullRequestUpdate {
    pub fn from_event(event: &Event) -> Option<Self> {
        if event.kind != Kind::GitPullRequestUpdate {
            return None;
        }
        let mut pr_event_id = None;
        let mut current_commit = None;
        let mut merge_base = None;
        let mut clone_urls = Vec::new();
        for tag in event.tags.iter() {
            let v = tag.as_slice();
            if v.len() < 2 {
                continue;
            }
            match v[0].as_str() {
                "E" | "e" if pr_event_id.is_none() => {
                    if let Ok(id) = EventId::from_hex(&v[1]) {
                        pr_event_id = Some(id.to_hex());
                    }
                }
                "c" | "commit" => current_commit = Some(v[1].trim().to_string()),
                "merge-base" | "parent-commit" => merge_base = Some(v[1].trim().to_string()),
                "clone" => {
                    for u in v.iter().skip(1) {
                        push_unique(&mut clone_urls, u.clone());
                    }
                }
                _ => {}
            }
        }
        let pr_event_id = pr_event_id?;
        Some(Self {
            pr_event_id,
            current_commit,
            merge_base,
            clone_urls,
            event_id: event.id.to_hex(),
            pubkey: event.pubkey.to_hex(),
            created_at: event.created_at.as_secs(),
        })
    }
}

/// Discussion parsed from NIP-23 Kind 30023 (with `a = 30617:...`) OR legacy Kind 9805.
#[derive(Debug, Clone, PartialEq)]
pub struct Discussion {
    /// Repository naddr this discussion belongs to
    pub repository_naddr: String,
    /// Event kind (`30023` NIP-23 or legacy `9805`)
    pub kind: u16,
    /// Optional NIP-23 replaceable `d` identifier
    pub d_tag: Option<String>,
    /// Discussion content (markdown)
    pub content: String,
    /// Subject/title (`title` on 30023, `subject` on 9805)
    pub subject: Option<String>,
    /// Category (`category` tag or first `#t`)
    pub category: Option<String>,
    /// Status (`open` / `closed`)
    pub status: String,
    /// Labels (from `t` tags, excluding category)
    pub labels: Vec<String>,
    /// Event ID (hex)
    pub event_id: String,
    /// Author pubkey (hex)
    pub pubkey: String,
    /// Created timestamp
    pub created_at: u64,
    /// Comment count
    pub comment_count: u32,
}
impl Discussion {
    pub const KIND: u16 = 9805;
    /// Parse a Discussion from NIP-23 `Kind::LongFormTextNote` (scoped to a `30617:` repo)
    /// or legacy `Kind::Custom(9805)`.
    pub fn from_event(event: &Event) -> Option<Self> {
        let is_nip23 = event.kind == Kind::LongFormTextNote;
        let is_legacy = event.kind == Kind::Custom(Self::KIND);
        if !is_nip23 && !is_legacy {
            return None;
        }
        let mut repository = None;
        let mut d_tag = None;
        let mut subject = None;
        let mut explicit_category = None;
        let mut status = "open".to_string();
        let mut hashtags = Vec::new();

        for tag in event.tags.iter() {
            if let Ok(Nip01Tag::Coordinate { coordinate, .. }) = Nip01Tag::try_from(tag)
                && coordinate.kind == Kind::GitRepoAnnouncement
            {
                repository = Some(coordinate.clone());
            }
            match tag.kind() {
                "d" => d_tag = tag.content().map(|s| s.to_string()),
                "title" | "subject" => {
                    if let Some(s) = tag.content().filter(|s| !s.trim().is_empty()) {
                        subject = Some(s.to_string());
                    }
                }
                "category" => {
                    if let Some(c) = tag.content().filter(|s| !s.trim().is_empty()) {
                        explicit_category = Some(c.trim().to_ascii_lowercase());
                    }
                }
                "status" => {
                    if let Some(s) = tag.content().filter(|s| !s.trim().is_empty()) {
                        status = s.trim().to_ascii_lowercase();
                    }
                }
                "t" => {
                    if let Some(t) = tag.content() {
                        push_unique(&mut hashtags, t.to_ascii_lowercase());
                    }
                }
                _ => {}
            }
        }
        let repository = repository?;
        let repository_naddr = Nip19Coordinate::new(repository, vec![])
            .to_bech32()
            .unwrap_or_default();
        let category = explicit_category.or_else(|| hashtags.first().cloned());
        let labels: Vec<String> = hashtags
            .into_iter()
            .filter(|h| category.as_deref() != Some(h.as_str()))
            .collect();
        Some(Self {
            repository_naddr,
            kind: event.kind.as_u16(),
            d_tag,
            content: event.content.clone(),
            subject,
            category,
            status,
            labels,
            event_id: event.id.to_hex(),
            pubkey: event.pubkey.to_hex(),
            created_at: event.created_at.as_secs(),
            comment_count: 0,
        })
    }
    /// Format author identity as short bech32 `npub1...`.
    pub fn pubkey_display(&self) -> String {
        format_npub_short(&self.pubkey)
    }
}

/// NIP-82 Software Asset (Kind 3063) linked to a NIP-82 Release (`30063`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub event_id: String,
    pub url: String,
    pub sha256: Option<String>,
    pub mime: Option<String>,
    pub size: Option<u64>,
    pub version: Option<String>,
    pub filename: Option<String>,
}

impl ReleaseAsset {
    pub const KIND: u16 = 3063;

    pub fn from_event(event: &Event) -> Option<Self> {
        if event.kind != Kind::Custom(Self::KIND) {
            return None;
        }
        let mut url = None;
        let mut sha256 = None;
        let mut mime = None;
        let mut size = None;
        let mut version = None;
        let mut filename = None;

        for tag in event.tags.iter() {
            match tag.kind() {
                "url" => {
                    if let Some(u) = tag.content()
                        && (u.starts_with("https://") || u.starts_with("http://"))
                    {
                        url = Some(u.to_string());
                    }
                }
                "x" => sha256 = tag.content().map(|s| s.to_string()),
                "m" => mime = tag.content().map(|s| s.to_string()),
                "size" => size = tag.content().and_then(|s| s.parse().ok()),
                "version" => version = tag.content().map(|s| s.to_string()),
                "filename" | "name" => filename = tag.content().map(|s| s.to_string()),
                _ => {}
            }
        }
        let url = url?;
        Some(Self {
            event_id: event.id.to_hex(),
            url,
            sha256,
            mime,
            size,
            version,
            filename,
        })
    }
}

/// Release parsed from addressable NIP-82 Kind `30063` (`Kind::ReleaseArtifactSet`)
/// OR legacy Kind `1626` (read-only backwards compatibility).
#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    /// Repository naddr this release belongs to
    pub repository_naddr: String,
    /// Event kind (`30063` NIP-82 addressable or legacy `1626`)
    pub kind: u16,
    /// Addressable `d` tag (`<repo>@<version>` or `<tag_name>`)
    pub d_tag: String,
    /// Tag name / version
    pub tag_name: String,
    /// Human-readable title
    pub title: Option<String>,
    /// Release notes (markdown content)
    pub description: String,
    /// Download/asset URLs (plain `url` tags or hydrated from Kind `3063` assets)
    pub assets: Vec<String>,
    /// Structured NIP-82 Kind `3063` assets (with SHA-256 / size / MIME)
    pub structured_assets: Vec<ReleaseAsset>,
    /// Linked Kind `3063` asset event IDs
    pub asset_event_ids: Vec<String>,
    /// Whether this is a pre-release
    pub prerelease: bool,
    /// Event ID (hex)
    pub event_id: String,
    /// Author pubkey (hex)
    pub pubkey: String,
    /// Created timestamp
    pub created_at: u64,
}
impl Release {
    pub const KIND: u16 = 30063;
    pub const LEGACY_KIND: u16 = 1626;

    /// Parse a Release from a Kind `30063` (NIP-82) or legacy Kind `1626` event.
    pub fn from_event(event: &Event) -> Option<Self> {
        let is_nip82 = event.kind == Kind::ReleaseArtifactSet;
        let is_legacy = event.kind == Kind::Custom(Self::LEGACY_KIND);
        if !is_nip82 && !is_legacy {
            return None;
        }
        let mut d_tag = None;
        let mut version = None;
        let mut title = None;
        let mut repository = None;
        let mut assets = Vec::new();
        let mut asset_event_ids = Vec::new();
        let mut prerelease = false;
        for tag in event.tags.iter() {
            if let Ok(Nip01Tag::Coordinate { coordinate, .. }) = Nip01Tag::try_from(tag)
                && coordinate.kind == Kind::GitRepoAnnouncement
            {
                repository = Some(coordinate.clone());
            }
            match tag.kind() {
                "d" => d_tag = tag.content().map(|s| s.to_string()),
                "version" => version = tag.content().map(|s| s.to_string()),
                "name" | "title" => {
                    if let Some(n) = tag.content().filter(|s| !s.trim().is_empty()) {
                        title = Some(n.to_string());
                    }
                }
                "url" => {
                    if let Some(u) = tag.content()
                        && (u.starts_with("https://") || u.starts_with("http://"))
                    {
                        push_unique(&mut assets, u.to_string());
                    }
                }
                "e" => {
                    if let Some(eid) = tag.content()
                        && EventId::from_hex(eid).is_ok()
                    {
                        push_unique(&mut asset_event_ids, eid.to_string());
                    }
                }
                "prerelease" => {
                    if let Some(v) = tag.content() {
                        prerelease = parse_truthy(v);
                    }
                }
                _ => {}
            }
        }
        let d_tag = d_tag.or_else(|| version.clone())?;
        let tag_name = version.unwrap_or_else(|| {
            d_tag
                .rsplit_once('@')
                .map(|(_, v)| v.to_string())
                .unwrap_or_else(|| d_tag.clone())
        });
        let repository = repository?;
        let repository_naddr = Nip19Coordinate::new(repository, vec![])
            .to_bech32()
            .unwrap_or_default();
        Some(Self {
            repository_naddr,
            kind: event.kind.as_u16(),
            d_tag,
            tag_name,
            title,
            description: event.content.clone(),
            assets,
            structured_assets: Vec::new(),
            asset_event_ids,
            prerelease,
            event_id: event.id.to_hex(),
            pubkey: event.pubkey.to_hex(),
            created_at: event.created_at.as_secs(),
        })
    }
}

/// Bounty status for Kind 9806 events
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BountyStatus {
    #[default]
    Pending,
    Claimed,
    Paying,
    Paid,
    Cancelled,
}
impl BountyStatus {
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "claimed" => Self::Claimed,
            "paying" => Self::Paying,
            "paid" | "released" => Self::Paid,
            "cancelled" | "canceled" => Self::Cancelled,
            _ => Self::Pending,
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            Self::Pending => "Pending",
            Self::Claimed => "Claimed",
            Self::Paying => "Paying",
            Self::Paid => "Paid",
            Self::Cancelled => "Cancelled",
        }
    }
    /// Ordinal precedence for monotonic state folding when timestamps tie.
    fn rank(&self) -> u8 {
        match self {
            Self::Pending => 0,
            Self::Claimed => 1,
            Self::Paying => 2,
            Self::Paid => 3,
            Self::Cancelled => 3,
        }
    }
}

/// Bounty parsed from a Kind 9806 event (or folded across its status-update chain).
#[derive(Debug, Clone, PartialEq)]
pub struct Bounty {
    /// Root bounty event ID (hex) — equals `event_id` for root bounty creations,
    /// or references the root bounty for status-transition events.
    pub root_event_id: String,
    /// Issue event ID this bounty is attached to
    pub issue_event_id: String,
    /// Optional repository coordinate (`30617:<pk>:<d>`)
    pub repository_coord: Option<String>,
    /// Amount in satoshis
    pub amount_sats: u64,
    /// Bounty status
    pub status: BountyStatus,
    /// Latest state event ID (hex)
    pub event_id: String,
    /// Original bounty creator pubkey (hex)
    pub pubkey: String,
    /// Created/updated timestamp
    pub created_at: u64,
    /// Claimer pubkey (hex)
    pub claimer: Option<String>,
}
impl Bounty {
    pub const KIND: u16 = 9806;
    /// Parse a single Kind 9806 event.
    pub fn from_event(event: &Event) -> Option<Self> {
        if event.kind != Kind::Custom(Self::KIND) {
            return None;
        }
        let mut e_tags: Vec<(String, Option<String>)> = Vec::new();
        let mut claimed_by_pubkey: Option<String> = None;
        let mut unmarked_p_pubkey: Option<String> = None;
        let mut amount_sats = 0u64;
        let mut status_from_tag: Option<BountyStatus> = None;
        let mut a_repository_coord: Option<String> = None;
        let mut repo_tag_coord: Option<String> = None;

        for tag in event.tags.iter() {
            let v = tag.as_slice();
            if v.len() >= 2 && v[0] == "e" && EventId::from_hex(&v[1]).is_ok() {
                let marker = v.get(3).cloned().filter(|s| !s.is_empty());
                e_tags.push((v[1].clone(), marker));
                continue;
            }
            if v.len() >= 2
                && v[0] == "p"
                && let Ok(pk) = PublicKey::parse(v[1].trim())
            {
                let hex = pk.to_hex();
                let role = v
                    .get(3)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        v.get(2)
                            .map(|s| s.trim())
                            .filter(|s| !s.is_empty() && !s.contains("://"))
                    })
                    .map(str::to_ascii_lowercase);
                match role.as_deref() {
                    Some("claimed_by") | Some("claimer") => {
                        if claimed_by_pubkey.is_none() {
                            claimed_by_pubkey = Some(hex);
                        }
                    }
                    Some("creator") | Some("author") | Some("issuer") | Some("owner") => {}
                    _ => {
                        if unmarked_p_pubkey.is_none() {
                            unmarked_p_pubkey = Some(hex);
                        }
                    }
                }
                continue;
            }
            if let Ok(Nip01Tag::Coordinate { coordinate, .. }) = Nip01Tag::try_from(tag)
                && coordinate.kind == Kind::GitRepoAnnouncement
            {
                a_repository_coord = Some(coordinate.to_string());
                continue;
            }
            match tag.kind() {
                "amount" => {
                    if let Some(amt) = tag.content() {
                        amount_sats = amt.parse().unwrap_or(0);
                    }
                }
                "status" => {
                    if let Some(s) = tag.content() {
                        status_from_tag = Some(BountyStatus::from_str(s));
                    }
                }
                "repo" if repo_tag_coord.is_none() && v.len() >= 2 => {
                    let first = v[1].trim();
                    if !first.is_empty() {
                        if let Ok(coord) = Coordinate::parse(first)
                            && coord.kind == Kind::GitRepoAnnouncement
                        {
                            repo_tag_coord = Some(coord.to_string());
                        } else if let Some(name) =
                            v.get(2).map(|s| s.trim()).filter(|s| !s.is_empty())
                            && let Ok(pk) = PublicKey::parse(first)
                        {
                            repo_tag_coord = Some(
                                Coordinate::new(Kind::GitRepoAnnouncement, pk)
                                    .identifier(name)
                                    .to_string(),
                            );
                        } else if let Some((owner, name)) = first.split_once('/')
                            && !name.trim().is_empty()
                            && let Ok(pk) = PublicKey::parse(owner.trim())
                        {
                            repo_tag_coord = Some(
                                Coordinate::new(Kind::GitRepoAnnouncement, pk)
                                    .identifier(name.trim())
                                    .to_string(),
                            );
                        } else {
                            repo_tag_coord = Some(first.to_string());
                        }
                    }
                }
                _ => {}
            }
        }

        // Also support JSON content payloads (`{ amount, status, ... }`) from interoperable clients.
        if event.content.trim().starts_with('{')
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(event.content.trim())
        {
            if amount_sats == 0
                && let Some(amt) = val.get("amount").and_then(|v| v.as_u64())
            {
                amount_sats = amt;
            }
            if status_from_tag.is_none()
                && let Some(s) = val.get("status").and_then(|v| v.as_str())
            {
                status_from_tag = Some(BountyStatus::from_str(s));
            }
        }

        let status = status_from_tag.unwrap_or(BountyStatus::Pending);
        let repository_coord = a_repository_coord.or(repo_tag_coord);
        let claimer_pubkey = claimed_by_pubkey.or(unmarked_p_pubkey);

        // First `e` tag (or marker "issue") is the target issue; second `e` tag
        // (or marker "root") is the root bounty being updated.
        let issue_event_id = e_tags
            .iter()
            .find(|(_, m)| m.as_deref() == Some("issue"))
            .or_else(|| e_tags.first())
            .map(|(id, _)| id.clone())?;

        let root_event_id = e_tags
            .iter()
            .find(|(_, m)| m.as_deref() == Some("root"))
            .or_else(|| e_tags.iter().find(|(id, _)| id != &issue_event_id))
            .map(|(id, _)| id.clone())
            .unwrap_or_else(|| event.id.to_hex());

        let claimer = if status == BountyStatus::Claimed {
            Some(claimer_pubkey.unwrap_or_else(|| event.pubkey.to_hex()))
        } else {
            claimer_pubkey
        };

        Some(Self {
            root_event_id,
            issue_event_id,
            repository_coord,
            amount_sats,
            status,
            event_id: event.id.to_hex(),
            pubkey: event.pubkey.to_hex(),
            created_at: event.created_at.as_secs(),
            claimer,
        })
    }
}

/// Whether `actor_pubkey_hex` is authorized to manage/release/cancel/revert
/// `bounty` (must be the original bounty creator or the repository owner
/// encoded in the root bounty's `repository_coord`).
pub fn is_authorized_bounty_actor(actor_pubkey_hex: &str, bounty: &Bounty) -> bool {
    if actor_pubkey_hex.eq_ignore_ascii_case(&bounty.pubkey) {
        return true;
    }
    bounty
        .repository_coord
        .as_deref()
        .and_then(|c| c.split(':').nth(1))
        .is_some_and(|owner| actor_pubkey_hex.eq_ignore_ascii_case(owner))
}

/// Fold raw Kind 9806 bounty creation + status-update events into one canonical
/// `Bounty` per root bounty, preventing duplicate rows and inflated sat totals.
///
/// Authorization rules:
/// - Root creation sets `pubkey` (creator) and `amount_sats` (immutable).
/// - `Claimed` may be published by any claimant when currently `Pending`, or by
///   the bounty creator / repository owner to revert a definitively failed
///   `Paying` attempt back to `Claimed` (never overwriting `Paid` or `Cancelled`).
/// - `Paying`, `Paid`, and `Cancelled` transitions are only honored when authored
///   by the original bounty creator (or the repo owner if `repository_coord` is known).
pub fn fold_bounty_events(events: &[Event]) -> Vec<Bounty> {
    let mut parsed: Vec<Bounty> = events.iter().filter_map(Bounty::from_event).collect();
    if parsed.is_empty() {
        return Vec::new();
    }

    // Build parent pointer map so chained updates (`E1 -> E2 -> E3`) resolve to
    // the true root creation event `E1`.
    let mut parent_of: HashMap<String, String> = HashMap::new();
    for b in &parsed {
        if b.root_event_id != b.event_id {
            parent_of.insert(b.event_id.clone(), b.root_event_id.clone());
        }
    }
    let resolve_root = |start: &str| -> String {
        let mut cur = start.to_string();
        let mut hops = 0;
        while let Some(parent) = parent_of.get(&cur) {
            if parent == &cur || hops >= 16 {
                break;
            }
            cur = parent.clone();
            hops += 1;
        }
        cur
    };

    for b in &mut parsed {
        b.root_event_id = resolve_root(&b.root_event_id);
    }

    // Group by canonical root bounty event ID.
    let mut groups: HashMap<String, Vec<Bounty>> = HashMap::new();
    for b in parsed {
        groups.entry(b.root_event_id.clone()).or_default().push(b);
    }

    let mut folded = Vec::with_capacity(groups.len());
    for (root_id, mut chain) in groups {
        chain.sort_compact_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.status.rank().cmp(&b.status.rank()))
                .then_with(|| a.event_id.cmp(&b.event_id))
        });

        // Drop orphan update chains whose root creation event was not fetched;
        // otherwise an attacker could promote an arbitrary forged Claimed/Paid event as root.
        let Some(root_idx) = chain.iter().position(|b| b.event_id == root_id) else {
            continue;
        };
        let mut state = chain[root_idx].clone();
        let root_created_at = state.created_at;
        state.root_event_id = root_id.clone();

        for ev in chain {
            if ev.event_id == state.event_id || ev.created_at < root_created_at {
                continue;
            }
            let is_creator_or_owner = is_authorized_bounty_actor(&ev.pubkey, &state);

            match ev.status {
                BountyStatus::Pending => {}
                BountyStatus::Claimed => {
                    // Any claimant transitions Pending -> Claimed.
                    // The bounty creator or repo owner may also revert Paying -> Claimed
                    // after a definite (non-ambiguous) payment failure so transient
                    // Lightning errors never permanently brick a bounty in Paying.
                    // Never overwrite terminal Paid or Cancelled states.
                    if state.status == BountyStatus::Pending {
                        state.status = BountyStatus::Claimed;
                        state.claimer = ev.claimer.or_else(|| Some(ev.pubkey.clone()));
                        state.event_id = ev.event_id;
                        state.created_at = ev.created_at;
                    } else if state.status == BountyStatus::Paying && is_creator_or_owner {
                        state.status = BountyStatus::Claimed;
                        if ev.claimer.is_some() {
                            state.claimer = ev.claimer;
                        }
                        state.event_id = ev.event_id;
                        state.created_at = ev.created_at;
                    }
                }
                BountyStatus::Paying => {
                    if is_creator_or_owner
                        && state.status != BountyStatus::Paid
                        && state.status != BountyStatus::Cancelled
                    {
                        state.status = BountyStatus::Paying;
                        if ev.claimer.is_some() {
                            state.claimer = ev.claimer;
                        }
                        state.event_id = ev.event_id;
                        state.created_at = ev.created_at;
                    }
                }
                BountyStatus::Paid => {
                    if is_creator_or_owner {
                        state.status = BountyStatus::Paid;
                        if ev.claimer.is_some() {
                            state.claimer = ev.claimer;
                        }
                        state.event_id = ev.event_id;
                        state.created_at = ev.created_at;
                    }
                }
                BountyStatus::Cancelled => {
                    if is_creator_or_owner && state.status != BountyStatus::Paid {
                        state.status = BountyStatus::Cancelled;
                        state.event_id = ev.event_id;
                        state.created_at = ev.created_at;
                    }
                }
            }
        }
        folded.push(state);
    }

    folded.sort_compact_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| a.root_event_id.cmp(&b.root_event_id)));
    folded
}

/// Review state for persisted PR reviews
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewState {
    #[default]
    Commented,
    Approved,
    ChangesRequested,
}
impl ReviewState {
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "approved" => Self::Approved,
            "changes_requested" => Self::ChangesRequested,
            _ => Self::Commented,
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            Self::Approved => "Approved",
            Self::ChangesRequested => "Changes Requested",
            Self::Commented => "Commented",
        }
    }
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::ChangesRequested => "changes_requested",
            Self::Commented => "commented",
        }
    }
}

/// Persisted PR review — parses structured NIP-22 Kind `1111` reviews
/// (`L = "nostr.git.review"` + `l = state`) AND legacy Kind `9807` reviews.
#[derive(Debug, Clone, PartialEq)]
pub struct PersistedReview {
    /// PR event ID this review targets
    pub pr_event_id: String,
    /// Review content
    pub content: String,
    /// Review state
    pub state: ReviewState,
    /// Event ID (hex)
    pub event_id: String,
    /// Author pubkey (hex)
    pub pubkey: String,
    /// Created timestamp
    pub created_at: u64,
}
impl PersistedReview {
    pub const KIND: u16 = 9807;

    /// Parse a PersistedReview from either structured NIP-22 `Kind::Comment` (1111)
    /// or legacy `Kind::Custom(9807)`.
    pub fn from_event(event: &Event) -> Option<Self> {
        if event.kind == Kind::Custom(Self::KIND) {
            let mut pr_event_id = None;
            let mut state = ReviewState::Commented;
            for tag in event.tags.iter() {
                if let Ok(Nip10Tag::Event { id, .. }) = Nip10Tag::try_from(tag)
                    && pr_event_id.is_none()
                {
                    pr_event_id = Some(id.to_hex());
                }
                if tag.kind() == "state"
                    && let Some(s) = tag.content()
                {
                    state = ReviewState::from_str(s);
                }
            }
            let pr_event_id = pr_event_id?;
            return Some(Self {
                pr_event_id,
                content: event.content.clone(),
                state,
                event_id: event.id.to_hex(),
                pubkey: event.pubkey.to_hex(),
                created_at: event.created_at.as_secs(),
            });
        }

        if event.kind == Kind::Comment {
            let mut has_review_ns = false;
            let mut review_state = None;
            let mut pr_event_id = None;
            for tag in event.tags.iter() {
                let v = tag.as_slice();
                if v.len() >= 2 {
                    match v[0].as_str() {
                        "L" if v[1] == REVIEW_LABEL_NAMESPACE => has_review_ns = true,
                        "l" if v.get(2).map(|s| s.as_str()) == Some(REVIEW_LABEL_NAMESPACE) => {
                            has_review_ns = true;
                            review_state = Some(ReviewState::from_str(&v[1]));
                        }
                        "E" if pr_event_id.is_none() => {
                            if let Ok(id) = EventId::from_hex(&v[1]) {
                                pr_event_id = Some(id.to_hex());
                            }
                        }
                        "e" if pr_event_id.is_none() => {
                            if let Ok(id) = EventId::from_hex(&v[1]) {
                                pr_event_id = Some(id.to_hex());
                            }
                        }
                        _ => {}
                    }
                }
            }
            if !has_review_ns {
                return None;
            }
            let pr_event_id = pr_event_id?;
            return Some(Self {
                pr_event_id,
                content: event.content.clone(),
                state: review_state.unwrap_or(ReviewState::Commented),
                event_id: event.id.to_hex(),
                pubkey: event.pubkey.to_hex(),
                created_at: event.created_at.as_secs(),
            });
        }

        None
    }
}

/// NIP-32 Label Overlay (Kind 1985) attached to a NIP-34 issue/PR/repo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelOverlay {
    pub target_event_id: String,
    pub namespace: Option<String>,
    pub labels: Vec<String>,
    pub pubkey: String,
    pub event_id: String,
    pub created_at: u64,
}

impl LabelOverlay {
    pub fn from_event(event: &Event) -> Option<Self> {
        if event.kind != Kind::Label {
            return None;
        }
        let mut target_event_id = None;
        let mut namespace = None;
        let mut labels = Vec::new();
        for tag in event.tags.iter() {
            let v = tag.as_slice();
            if v.len() < 2 {
                continue;
            }
            match v[0].as_str() {
                "e" if target_event_id.is_none() => {
                    if let Ok(id) = EventId::from_hex(&v[1]) {
                        target_event_id = Some(id.to_hex());
                    }
                }
                "L" => namespace = Some(v[1].clone()),
                "l" => push_unique(&mut labels, v[1].to_ascii_lowercase()),
                _ => {}
            }
        }
        let target_event_id = target_event_id?;
        if labels.is_empty() {
            return None;
        }
        Some(Self {
            target_event_id,
            namespace,
            labels,
            pubkey: event.pubkey.to_hex(),
            event_id: event.id.to_hex(),
            created_at: event.created_at.as_secs(),
        })
    }
}

/// Draft NIP-100 Kanban Board (Kind 30301) scoped to a NIP-34 repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KanbanBoard {
    pub d_tag: String,
    pub title: String,
    pub description: Option<String>,
    pub repository_coord: String,
    pub columns: Vec<(String, String)>, // (id, title)
    pub pubkey: String,
    pub event_id: String,
    pub created_at: u64,
}

impl KanbanBoard {
    pub const KIND: u16 = 30301;

    /// Canonical Nostr addressable coordinate (`30301:<pubkey>:<d_tag>`).
    pub fn coordinate(&self) -> String {
        format!("{}:{}:{}", Self::KIND, self.pubkey, self.d_tag)
    }

    pub fn from_event(event: &Event) -> Option<Self> {
        if event.kind != Kind::Custom(Self::KIND) {
            return None;
        }
        let mut d_tag = None;
        let mut title = None;
        let mut description = None;
        let mut repository_coord = None;
        let mut columns = Vec::new();

        for tag in event.tags.iter() {
            let v = tag.as_slice();
            if v.len() < 2 {
                continue;
            }
            match v[0].as_str() {
                "d" => d_tag = Some(v[1].clone()),
                "title" | "name" => title = Some(v[1].clone()),
                "description" => description = Some(v[1].clone()),
                "a" if v[1].starts_with("30617:") => repository_coord = Some(v[1].clone()),
                "col" if v.len() >= 3 => {
                    columns.push((v[1].clone(), v[2].clone()));
                }
                _ => {}
            }
        }
        let d_tag = d_tag?;
        let repository_coord = repository_coord?;
        if columns.is_empty() {
            columns = vec![
                ("todo".to_string(), "To Do".to_string()),
                ("in_progress".to_string(), "In Progress".to_string()),
                ("done".to_string(), "Done".to_string()),
            ];
        }
        Some(Self {
            title: title.unwrap_or_else(|| d_tag.clone()),
            d_tag,
            description,
            repository_coord,
            columns,
            pubkey: event.pubkey.to_hex(),
            event_id: event.id.to_hex(),
            created_at: event.created_at.as_secs(),
        })
    }
}

/// Draft NIP-100 Kanban Card (Kind 30302) linked to a board (`30301`) and
/// optionally tracking an Issue (`1621`) or PR (`1617`/`1618`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KanbanCard {
    pub d_tag: String,
    pub board_coord: String,
    pub title: String,
    pub content: String,
    pub column_id: String,
    pub rank: u32,
    pub tracked_event_id: Option<String>,
    pub tracked_kind: Option<u16>,
    pub pubkey: String,
    pub event_id: String,
    pub created_at: u64,
}

impl KanbanCard {
    pub const KIND: u16 = 30302;

    pub fn from_event(event: &Event) -> Option<Self> {
        if event.kind != Kind::Custom(Self::KIND) {
            return None;
        }
        let mut d_tag = None;
        let mut board_coord = None;
        let mut title = None;
        let mut column_id = "todo".to_string();
        let mut rank = 0u32;
        let mut tracked_event_id = None;
        let mut tracked_kind = None;

        for tag in event.tags.iter() {
            let v = tag.as_slice();
            if v.len() < 2 {
                continue;
            }
            match v[0].as_str() {
                "d" => d_tag = Some(v[1].clone()),
                "a" if v[1].starts_with("30301:") => board_coord = Some(v[1].clone()),
                "title" => title = Some(v[1].clone()),
                "s" => column_id = v[1].trim().to_ascii_lowercase(),
                "rank" => rank = v[1].parse().unwrap_or(0),
                "e" if tracked_event_id.is_none() => {
                    if let Ok(id) = EventId::from_hex(&v[1]) {
                        tracked_event_id = Some(id.to_hex());
                    }
                }
                "k" => tracked_kind = v[1].parse().ok(),
                _ => {}
            }
        }
        let d_tag = d_tag?;
        let board_coord = board_coord?;
        Some(Self {
            title: title.unwrap_or_else(|| d_tag.clone()),
            d_tag,
            board_coord,
            content: event.content.clone(),
            column_id,
            rank,
            tracked_event_id,
            tracked_kind,
            pubkey: event.pubkey.to_hex(),
            event_id: event.id.to_hex(),
            created_at: event.created_at.as_secs(),
        })
    }
}

/// Git comment (Kind 1111 NIP-22 Comment or legacy Kind 1622 GitReply)
#[derive(Debug, Clone, PartialEq)]
pub struct GitComment {
    /// Comment content
    pub content: String,
    /// Target event ID being commented on
    pub target_event_id: String,
    /// Root event ID (for threading)
    pub root_event_id: Option<String>,
    /// Repository naddr (if tagged)
    pub repository_naddr: Option<String>,
    /// True if this comment carries inline diff `file` + `line` tags
    pub is_inline_diff: bool,
    /// Event ID (hex)
    pub event_id: String,
    /// Author pubkey (hex)
    pub pubkey: String,
    /// Created timestamp
    pub created_at: u64,
}
impl GitComment {
    /// Parse a GitComment from a Kind 1111 (`Comment`) or legacy Kind 1622 (`GitReply`) event.
    pub fn from_event(event: &Event) -> Option<Self> {
        use nostr::nips::nip22::Nip22Tag;
        if event.kind != Kind::Comment && event.kind != Kind::GitReply {
            return None;
        }
        let mut target_event_id = None;
        let mut root_event_id = None;
        let mut repository = None;
        let mut has_file_tag = false;
        let mut has_line_tag = false;
        for tag in event.tags.iter() {
            if let Ok(Nip22Tag::Event { id, uppercase, .. }) = Nip22Tag::try_from(tag) {
                if uppercase {
                    if root_event_id.is_none() {
                        root_event_id = Some(id.to_hex());
                    }
                } else if target_event_id.is_none() {
                    target_event_id = Some(id.to_hex());
                }
            } else if let Ok(Nip10Tag::Event { id, marker, .. }) = Nip10Tag::try_from(tag) {
                match marker {
                    Some(Marker::Root) => {
                        if root_event_id.is_none() {
                            root_event_id = Some(id.to_hex());
                        }
                    }
                    Some(Marker::Reply) | None => {
                        if target_event_id.is_none() {
                            target_event_id = Some(id.to_hex());
                        }
                    }
                }
            }
            if let Ok(Nip22Tag::Coordinate { coordinate, .. }) = Nip22Tag::try_from(tag)
                && coordinate.kind == Kind::GitRepoAnnouncement
            {
                repository = Some(coordinate.clone());
            } else if let Ok(Nip01Tag::Coordinate { coordinate, .. }) = Nip01Tag::try_from(tag)
                && coordinate.kind == Kind::GitRepoAnnouncement
            {
                repository = Some(coordinate.clone());
            }
            match tag.kind() {
                "file" => has_file_tag = true,
                "line" => has_line_tag = true,
                _ => {}
            }
        }
        let target_event_id = target_event_id.or_else(|| root_event_id.clone())?;
        let repository_naddr = repository.map(|coord| {
            Nip19Coordinate::new(coord, vec![])
                .to_bech32()
                .unwrap_or_default()
        });
        Some(Self {
            content: event.content.clone(),
            target_event_id,
            root_event_id,
            repository_naddr,
            is_inline_diff: has_file_tag && has_line_tag,
            event_id: event.id.to_hex(),
            pubkey: event.pubkey.to_hex(),
            created_at: event.created_at.as_secs(),
        })
    }
}

/// Code Snippet (Kind 1337 - NIP-C0)
#[derive(Debug, Clone, PartialEq)]
pub struct DisplaySnippet {
    /// The actual code
    pub code: String,
    /// Programming language
    pub language: Option<String>,
    /// Filename
    pub name: Option<String>,
    /// File extension
    pub extension: Option<String>,
    /// Description
    pub description: Option<String>,
    /// Runtime specification
    pub runtime: Option<String>,
    /// License
    pub license: Option<String>,
    /// Dependencies
    pub dependencies: Vec<String>,
    /// Source repository URL or NIP-34 coordinate
    pub repo: Option<String>,
    /// Event ID (hex)
    pub event_id: String,
    /// Author pubkey (hex)
    pub pubkey: String,
    /// Created timestamp
    pub created_at: u64,
}
impl DisplaySnippet {
    /// Parse a DisplaySnippet from a Kind 1337 event (NIP-C0 `dep`/`repo` + legacy fallbacks).
    pub fn from_event(event: &Event) -> Option<Self> {
        if event.kind != Kind::CodeSnippet {
            return None;
        }
        let mut language = None;
        let mut name = None;
        let mut extension = None;
        let mut description = None;
        let mut runtime = None;
        let mut license = None;
        let mut dependencies = Vec::new();
        let mut repo = None;
        for tag in event.tags.iter() {
            match tag.kind() {
                "l" => {
                    if let Some(value) = tag.content() {
                        language = Some(value.to_ascii_lowercase());
                    }
                }
                "name" => {
                    if let Some(n) = tag.content() {
                        name = Some(n.to_string());
                    }
                }
                "extension" => {
                    if let Some(e) = tag.content() {
                        extension = Some(e.trim_start_matches('.').to_ascii_lowercase());
                    }
                }
                "description" => {
                    if let Some(d) = tag.content() {
                        description = Some(d.to_string());
                    }
                }
                "runtime" => {
                    if let Some(r) = tag.content() {
                        runtime = Some(r.to_string());
                    }
                }
                "license" => {
                    if let Some(l) = tag.content() {
                        license = Some(l.to_string());
                    }
                }
                "dep" | "dependency" => {
                    if let Some(d) = tag.content() {
                        push_unique(&mut dependencies, d.to_string());
                    }
                }
                "repo" | "repository" => {
                    if let Some(r) = tag.content() {
                        repo = Some(r.to_string());
                    }
                }
                _ => {}
            }
        }
        Some(Self {
            code: event.content.clone(),
            language,
            name,
            extension,
            description,
            runtime,
            license,
            dependencies,
            repo,
            event_id: event.id.to_hex(),
            pubkey: event.pubkey.to_hex(),
            created_at: event.created_at.as_secs(),
        })
    }
    /// Get display language (language or inferred from extension)
    pub fn display_language(&self) -> Option<&str> {
        if let Some(lang) = &self.language {
            return Some(lang.as_str());
        }
        if let Some(ext) = &self.extension {
            return Some(match ext.as_str() {
                "rs" => "rust",
                "js" | "mjs" | "cjs" => "javascript",
                "ts" | "mts" | "cts" => "typescript",
                "tsx" => "tsx",
                "jsx" => "jsx",
                "py" => "python",
                "rb" => "ruby",
                "go" => "go",
                "java" => "java",
                "c" | "h" => "c",
                "cpp" | "hpp" | "cc" | "cxx" => "cpp",
                "cs" => "csharp",
                "swift" => "swift",
                "kt" => "kotlin",
                "php" => "php",
                "sh" | "bash" | "zsh" => "bash",
                "sql" => "sql",
                "html" | "htm" => "html",
                "css" => "css",
                "json" => "json",
                "yaml" | "yml" => "yaml",
                "xml" => "xml",
                "md" => "markdown",
                "toml" => "toml",
                "nix" => "nix",
                _ => ext.as_str(),
            });
        }
        None
    }
}

/// Encode a repository coordinate to naddr bech32
pub fn encode_repo_naddr(
    coordinate: &Coordinate,
    relay_hints: &[RelayUrl],
) -> Result<String, Nip34Error> {
    use nostr::nips::nip19::{Nip19Coordinate, ToBech32};
    let nip19 = Nip19Coordinate::new(coordinate.clone(), relay_hints.to_vec());
    nip19.to_bech32()
}
/// Decode a repository naddr bech32 to coordinate
pub fn decode_repo_naddr(naddr: &str) -> Result<(Coordinate, Vec<RelayUrl>), Nip34Error> {
    use nostr::nips::nip19::{FromBech32, Nip19Coordinate};
    let decoded = Nip19Coordinate::from_bech32(naddr)?;
    let coordinate = Coordinate::new(decoded.coordinate.kind, decoded.coordinate.public_key)
        .identifier(decoded.coordinate.identifier);
    Ok((coordinate, decoded.relays))
}
/// Decode naddr to Coordinate only (convenience wrapper)
pub fn decode_naddr(naddr: &str) -> Result<Coordinate, Nip34Error> {
    let (coordinate, _) = decode_repo_naddr(naddr)?;
    Ok(coordinate)
}
/// Decode a nevent bech32 to event info
#[allow(clippy::type_complexity)]
pub fn decode_nevent(
    nevent: &str,
) -> Result<(EventId, Option<PublicKey>, Option<Kind>, Vec<RelayUrl>), Nip34Error> {
    use nostr::nips::nip19::{FromBech32, Nip19Event};
    let decoded = Nip19Event::from_bech32(nevent)?;
    Ok((
        decoded.event_id,
        decoded.author,
        decoded.kind,
        decoded.relays,
    ))
}
/// Decode hex, note1, nevent1, or nostr: URI to EventId.
pub fn decode_event_id(input: &str) -> Result<EventId, Nip34Error> {
    let trimmed = input.trim();
    if let Ok(id) = EventId::parse(trimmed) {
        return Ok(id);
    }
    if trimmed.starts_with("nevent1") || trimmed.starts_with("nostr:nevent1") {
        let stripped = trimmed.strip_prefix("nostr:").unwrap_or(trimmed);
        let (event_id, _, _, _) = decode_nevent(stripped)?;
        return Ok(event_id);
    }
    Err(nostr::error::Error::with_static_message(
        nostr::error::ErrorKind::Malformed,
        "invalid event id",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_issue_status_from_kind() {
        assert_eq!(
            IssueStatus::from_kind(Kind::GitStatusOpen),
            Some(IssueStatus::Open)
        );
        assert_eq!(
            IssueStatus::from_kind(Kind::GitStatusApplied),
            Some(IssueStatus::Applied)
        );
        assert_eq!(
            IssueStatus::from_kind(Kind::GitStatusClosed),
            Some(IssueStatus::Closed)
        );
        assert_eq!(
            IssueStatus::from_kind(Kind::GitStatusDraft),
            Some(IssueStatus::Draft)
        );
    }

    #[test]
    fn test_decode_event_id_accepts_hex_note1_nevent1() {
        let keys = Keys::generate();
        let ev = EventBuilder::new(Kind::TextNote, "hi").finalize(&keys).unwrap();
        let hex = ev.id.to_hex();
        let note1 = ev.id.to_bech32().unwrap();
        let nevent1 = nostr::nips::nip19::Nip19Event::new(ev.id)
            .author(keys.public_key())
            .kind(Kind::GitIssue)
            .to_bech32()
            .unwrap();
        assert_eq!(decode_event_id(&hex).unwrap(), ev.id);
        assert_eq!(decode_event_id(&note1).unwrap(), ev.id);
        assert_eq!(decode_event_id(&nevent1).unwrap(), ev.id);
        assert!(decode_event_id("not-an-id").is_err());
    }

    #[test]
    fn test_repository_multi_tag_scp_htree_tombstone_and_privacy() {
        let keys = Keys::generate();
        let maint = Keys::generate();
        let ev = EventBuilder::new(Kind::GitRepoAnnouncement, "")
            .tags([
                Tag::identifier("nostr-blue"),
                Tag::custom("name", ["nostr.blue"]),
                Tag::custom("clone", ["git@github.com:org/repo.git", "https://relay.ngit.dev/npub1a/repo.git"]),
                Tag::custom("clone", ["htree://npub1a/repo"]),
                Tag::custom("relays", ["wss://relay.ngit.dev", "nos.lol"]),
                Tag::custom("maintainers", [maint.public_key().to_bech32().unwrap()]),
                Tag::custom("t", ["Rust"]),
                Tag::custom("source", ["https://github.com/org/repo"]),
                Tag::custom("public-read", ["false"]),
                Tag::custom("deleted", ["true"]),
                Tag::custom("zap", [maint.public_key().to_hex(), "".to_string(), "50".to_string()]),
            ])
            .finalize(&keys)
            .unwrap();
        let repo = Repository::from_event(&ev).unwrap();
        assert_eq!(repo.clone.len(), 3);
        assert_eq!(repo.relays.len(), 2);
        assert!(repo.relays.contains(&"wss://nos.lol".to_string()));
        assert_eq!(repo.maintainers, vec![maint.public_key().to_hex()]);
        assert_eq!(repo.topics, vec!["rust".to_string()]);
        assert_eq!(repo.source.as_deref(), Some("https://github.com/org/repo"));
        assert!(!repo.public_read);
        assert!(repo.deleted);
        assert_eq!(repo.zap_splits.len(), 1);
    }

    #[test]
    fn test_pull_request_1618_and_1619_update() {
        let owner = Keys::generate();
        let author = Keys::generate();
        let coord = Coordinate::new(Kind::GitRepoAnnouncement, owner.public_key()).identifier("app");
        let issue_ev = EventBuilder::new(Kind::GitIssue, "bug")
            .tag(Tag::coordinate(coord.clone(), None))
            .finalize(&owner)
            .unwrap();
        let pr_ev = EventBuilder::new(Kind::GitPullRequest, "Fixes everything")
            .tags([
                Tag::coordinate(coord.clone(), None),
                Tag::public_key(owner.public_key()),
                Tag::custom("subject", ["Add NIP-34 1618 support"]),
                Tag::custom("c", ["1111111111111111111111111111111111111111"]),
                Tag::custom("merge-base", ["0000000000000000000000000000000000000000"]),
                Tag::custom("branch-name", ["feat/1618"]),
                Tag::custom("clone", ["https://relay.ngit.dev/npub1x/app.git"]),
                Tag::custom("e", [issue_ev.id.to_hex(), String::new(), String::new(), "closes".to_string()]),
            ])
            .custom_created_at(Timestamp::from(100))
            .finalize(&author)
            .unwrap();
        let mut pr = PullRequest::from_event(&pr_ev).unwrap();
        assert!(pr.is_branch_pr());
        assert_eq!(pr.display_title(), "Add NIP-34 1618 support");
        assert_eq!(pr.commit.as_deref(), Some("1111111111111111111111111111111111111111"));
        assert_eq!(pr.linked_issues, vec![issue_ev.id.to_hex()]);

        let upd_ev = EventBuilder::new(Kind::GitPullRequestUpdate, "")
            .tags([
                Tag::coordinate(coord, None),
                Tag::custom("E", [pr_ev.id.to_hex()]),
                Tag::custom("c", ["2222222222222222222222222222222222222222"]),
                Tag::custom("clone", ["https://git.shakespeare.diy/npub1x/app.git"]),
            ])
            .custom_created_at(Timestamp::from(200))
            .finalize(&author)
            .unwrap();
        let upd = PullRequestUpdate::from_event(&upd_ev).unwrap();
        pr.apply_update(&upd);
        assert_eq!(pr.commit.as_deref(), Some("2222222222222222222222222222222222222222"));
        assert_eq!(pr.updated_at, Some(200));
    }

    #[test]
    fn test_nipc0_snippet_dep_and_repo_tags() {
        let keys = Keys::generate();
        let snippet = nostr::nips::nipc0::CodeSnippet::new("fn main() {}")
            .language("Rust")
            .name("main.rs")
            .extension("rs")
            .dependencies("serde")
            .repo("https://github.com/org/repo");
        let ev = snippet.into_event_builder().finalize(&keys).unwrap();
        let parsed = DisplaySnippet::from_event(&ev).unwrap();
        assert_eq!(parsed.dependencies, vec!["serde".to_string()]);
        assert_eq!(parsed.repo.as_deref(), Some("https://github.com/org/repo"));
    }

    #[test]
    fn test_bounty_chain_folding_prevents_duplicates_and_unauthorized_paid() {
        let creator = Keys::generate();
        let claimer = Keys::generate();
        let stranger = Keys::generate();
        let issue = EventBuilder::new(Kind::TextNote, "issue").finalize(&creator).unwrap();

        let root = EventBuilder::new(Kind::Custom(Bounty::KIND), "")
            .tags([
                Tag::event(issue.id),
                Tag::custom("amount", ["5000"]),
                Tag::custom("status", ["pending"]),
            ])
            .custom_created_at(Timestamp::from(100))
            .finalize(&creator)
            .unwrap();

        let claimed = EventBuilder::new(Kind::Custom(Bounty::KIND), "")
            .tags([
                Tag::event(issue.id),
                Tag::event(root.id),
                Tag::custom("amount", ["5000"]),
                Tag::custom("status", ["claimed"]),
                Tag::public_key(claimer.public_key()),
            ])
            .custom_created_at(Timestamp::from(200))
            .finalize(&claimer)
            .unwrap();

        // Stranger tries to forge a "paid" event — must be ignored!
        let forged_paid = EventBuilder::new(Kind::Custom(Bounty::KIND), "")
            .tags([
                Tag::event(issue.id),
                Tag::event(root.id),
                Tag::custom("amount", ["5000"]),
                Tag::custom("status", ["paid"]),
            ])
            .custom_created_at(Timestamp::from(250))
            .finalize(&stranger)
            .unwrap();

        let folded = fold_bounty_events(&[root.clone(), claimed.clone(), forged_paid]);
        assert_eq!(folded.len(), 1);
        assert_eq!(folded[0].status, BountyStatus::Claimed);
        assert_eq!(folded[0].amount_sats, 5000);
        assert_eq!(folded[0].claimer, Some(claimer.public_key().to_hex()));

        // Creator marks paying -> paid.
        let paying = EventBuilder::new(Kind::Custom(Bounty::KIND), "")
            .tags([
                Tag::event(issue.id),
                Tag::event(claimed.id),
                Tag::custom("amount", ["5000"]),
                Tag::custom("status", ["paying"]),
            ])
            .custom_created_at(Timestamp::from(300))
            .finalize(&creator)
            .unwrap();
        let paid = EventBuilder::new(Kind::Custom(Bounty::KIND), "")
            .tags([
                Tag::event(issue.id),
                Tag::event(claimed.id),
                Tag::custom("amount", ["5000"]),
                Tag::custom("status", ["paid"]),
            ])
            .custom_created_at(Timestamp::from(400))
            .finalize(&creator)
            .unwrap();

        let folded_paid = fold_bounty_events(&[root, claimed, paying, paid]);
        assert_eq!(folded_paid.len(), 1);
        assert_eq!(folded_paid[0].status, BountyStatus::Paid);
        assert_eq!(folded_paid[0].amount_sats, 5000);
    }

    #[test]
    fn test_bounty_authorized_paying_revert_and_retry_without_allowing_stranger_or_post_paid() {
        let creator = Keys::generate();
        let repo_owner = Keys::generate();
        let claimer = Keys::generate();
        let stranger = Keys::generate();
        let issue = EventBuilder::new(Kind::TextNote, "issue")
            .finalize(&creator)
            .unwrap();
        let repo_coord = Coordinate::new(Kind::GitRepoAnnouncement, repo_owner.public_key())
            .identifier("demo");

        let root = EventBuilder::new(Kind::Custom(Bounty::KIND), "")
            .tags([
                Tag::event(issue.id),
                Tag::coordinate(repo_coord.clone(), None),
                Tag::custom("amount", ["2000"]),
                Tag::custom("status", ["pending"]),
            ])
            .custom_created_at(Timestamp::from(100))
            .finalize(&creator)
            .unwrap();

        let claimed = EventBuilder::new(Kind::Custom(Bounty::KIND), "")
            .tags([
                Tag::event(issue.id),
                Tag::event(root.id),
                Tag::custom("amount", ["2000"]),
                Tag::custom("status", ["claimed"]),
                Tag::public_key(claimer.public_key()),
            ])
            .custom_created_at(Timestamp::from(200))
            .finalize(&claimer)
            .unwrap();

        let paying_first = EventBuilder::new(Kind::Custom(Bounty::KIND), "")
            .tags([
                Tag::event(issue.id),
                Tag::event(root.id),
                Tag::custom("amount", ["2000"]),
                Tag::custom("status", ["paying"]),
                Tag::public_key(claimer.public_key()),
            ])
            .custom_created_at(Timestamp::from(300))
            .finalize(&creator)
            .unwrap();

        // Stranger cannot revert Paying -> Claimed.
        let stranger_revert = EventBuilder::new(Kind::Custom(Bounty::KIND), "")
            .tags([
                Tag::event(issue.id),
                Tag::event(root.id),
                Tag::custom("amount", ["2000"]),
                Tag::custom("status", ["claimed"]),
                Tag::public_key(claimer.public_key()),
            ])
            .custom_created_at(Timestamp::from(301))
            .finalize(&stranger)
            .unwrap();
        let still_paying = fold_bounty_events(&[
            root.clone(),
            claimed.clone(),
            paying_first.clone(),
            stranger_revert,
        ]);
        assert_eq!(still_paying[0].status, BountyStatus::Paying);
        assert!(is_authorized_bounty_actor(&creator.public_key().to_hex(), &still_paying[0]));
        assert!(is_authorized_bounty_actor(&repo_owner.public_key().to_hex(), &still_paying[0]));
        assert!(!is_authorized_bounty_actor(&stranger.public_key().to_hex(), &still_paying[0]));

        // Creator reverts Paying -> Claimed after a definitive Lightning failure.
        let creator_revert = EventBuilder::new(Kind::Custom(Bounty::KIND), "")
            .tags([
                Tag::event(issue.id),
                Tag::event(root.id),
                Tag::custom("amount", ["2000"]),
                Tag::custom("status", ["claimed"]),
                Tag::public_key(claimer.public_key()),
            ])
            .custom_created_at(Timestamp::from(302))
            .finalize(&creator)
            .unwrap();
        let reverted = fold_bounty_events(&[
            root.clone(),
            claimed.clone(),
            paying_first.clone(),
            creator_revert.clone(),
        ]);
        assert_eq!(reverted[0].status, BountyStatus::Claimed);
        assert_eq!(reverted[0].claimer, Some(claimer.public_key().to_hex()));

        // Repo owner retries Paying -> Paid; a later revert after Paid is ignored.
        let paying_retry = EventBuilder::new(Kind::Custom(Bounty::KIND), "")
            .tags([
                Tag::event(issue.id),
                Tag::event(root.id),
                Tag::custom("amount", ["2000"]),
                Tag::custom("status", ["paying"]),
                Tag::public_key(claimer.public_key()),
            ])
            .custom_created_at(Timestamp::from(303))
            .finalize(&repo_owner)
            .unwrap();
        let paid = EventBuilder::new(Kind::Custom(Bounty::KIND), "")
            .tags([
                Tag::event(issue.id),
                Tag::event(root.id),
                Tag::custom("amount", ["2000"]),
                Tag::custom("status", ["paid"]),
                Tag::public_key(claimer.public_key()),
            ])
            .custom_created_at(Timestamp::from(304))
            .finalize(&repo_owner)
            .unwrap();
        let late_revert = EventBuilder::new(Kind::Custom(Bounty::KIND), "")
            .tags([
                Tag::event(issue.id),
                Tag::event(root.id),
                Tag::custom("amount", ["2000"]),
                Tag::custom("status", ["claimed"]),
                Tag::public_key(claimer.public_key()),
            ])
            .custom_created_at(Timestamp::from(305))
            .finalize(&creator)
            .unwrap();
        let final_state = fold_bounty_events(&[
            root,
            claimed,
            paying_first,
            creator_revert,
            paying_retry,
            paid,
            late_revert,
        ]);
        assert_eq!(final_state[0].status, BountyStatus::Paid);
    }

    #[test]
    fn test_repo_state_30618_parsing() {
        let keys = Keys::generate();
        let ev = EventBuilder::new(Kind::RepoState, "")
            .tags([
                Tag::identifier("nostr-blue"),
                Tag::custom("HEAD", ["ref: refs/heads/main"]),
                Tag::custom("refs/heads/main", ["1111111111111111111111111111111111111111"]),
                Tag::custom("refs/heads/dev", ["2222222222222222222222222222222222222222"]),
                Tag::custom("refs/tags/v1.0.0", ["1111111111111111111111111111111111111111"]),
            ])
            .finalize(&keys)
            .unwrap();
        let st = RepoState::from_event(&ev).unwrap();
        assert_eq!(st.head_branch.as_deref(), Some("main"));
        assert_eq!(st.ordered_branches(), vec!["main".to_string(), "dev".to_string()]);
        assert_eq!(st.tags.get("v1.0.0").map(String::as_str), Some("1111111111111111111111111111111111111111"));
    }

    #[test]
    fn pull_request_excludes_structural_root_tags_from_labels() {
        let keys = Keys::generate();
        let coord =
            Coordinate::new(Kind::GitRepoAnnouncement, keys.public_key()).identifier("demo");
        let ev = EventBuilder::new(Kind::GitPatch, "diff --git a/a b/a")
            .tags([
                Tag::coordinate(coord, None),
                Tag::hashtag("root"),
                Tag::hashtag("root-revision"),
                Tag::hashtag("cover-letter"),
                Tag::hashtag("security"),
            ])
            .finalize(&keys)
            .unwrap();
        let pr = PullRequest::from_event(&ev).expect("valid patch");
        assert!(pr.is_cover_letter);
        assert_eq!(pr.labels, vec!["security".to_string()]);
    }

    #[test]
    fn test_bounty_from_event_parses_p_markers_repo_fallback_and_json_content() {
        let creator = Keys::generate();
        let claimer = Keys::generate();
        let repo_owner = Keys::generate();
        let issue = EventBuilder::new(Kind::GitIssue, "issue")
            .finalize(&creator)
            .unwrap();
        let expected_coord =
            Coordinate::new(Kind::GitRepoAnnouncement, repo_owner.public_key()).identifier("core");

        // 1. Creator `p` tag before `claimed_by` `p` tag must NOT misidentify creator as claimer,
        //    and `["repo", coord]` must populate `repository_coord` when `a` is absent.
        let claimed_ev = EventBuilder::new(
            Kind::Custom(Bounty::KIND),
            r#"{"amount":12000,"status":"claimed"}"#,
        )
        .tags([
            Tag::custom("e", [issue.id.to_hex(), String::new(), "issue".to_string()]),
            Tag::custom("p", [creator.public_key().to_hex(), "creator".to_string()]),
            Tag::custom("p", [claimer.public_key().to_hex(), "claimed_by".to_string()]),
            Tag::custom("repo", [expected_coord.to_string()]),
        ])
        .finalize(&claimer)
        .unwrap();
        let parsed = Bounty::from_event(&claimed_ev).expect("parses interoperable bounty");
        assert_eq!(parsed.amount_sats, 12_000);
        assert_eq!(parsed.status, BountyStatus::Claimed);
        assert_eq!(parsed.claimer, Some(claimer.public_key().to_hex()));
        assert_eq!(parsed.repository_coord, Some(expected_coord.to_string()));

        // 2. Pending bounty with ONLY a `"creator"` `p` tag must leave `claimer = None`,
        //    and `["repo", owner, name]` fallback resolves into canonical `30617:<hex>:<name>`.
        let pending_ev = EventBuilder::new(Kind::Custom(Bounty::KIND), "")
            .tags([
                Tag::event(issue.id),
                Tag::custom(
                    "p",
                    [
                        creator.public_key().to_hex(),
                        "wss://relay.example.com".to_string(),
                        "creator".to_string(),
                    ],
                ),
                Tag::custom("amount", ["5000"]),
                Tag::custom("status", ["pending"]),
                Tag::custom("repo", [repo_owner.public_key().to_hex(), "core".to_string()]),
            ])
            .finalize(&creator)
            .unwrap();
        let pending = Bounty::from_event(&pending_ev).expect("parses pending bounty");
        assert_eq!(pending.claimer, None);
        assert_eq!(pending.repository_coord, Some(expected_coord.to_string()));

        // 3. Explicit `a` tag takes precedence over fallback `repo` tag.
        let other_coord =
            Coordinate::new(Kind::GitRepoAnnouncement, creator.public_key()).identifier("primary");
        let precedence_ev = EventBuilder::new(Kind::Custom(Bounty::KIND), "")
            .tags([
                Tag::event(issue.id),
                Tag::custom("repo", [expected_coord.to_string()]),
                Tag::coordinate(other_coord.clone(), None),
                Tag::custom("amount", ["1000"]),
            ])
            .finalize(&creator)
            .unwrap();
        let prec = Bounty::from_event(&precedence_ev).expect("parses bounty with a+repo");
        assert_eq!(prec.repository_coord, Some(other_coord.to_string()));
    }
}
