//! Publication Store — NKBIP-01 Publications (`kind 30040` index + `kind 30041` sections,
//! mixed leaf kinds `30818` / `30817` / `30023`), NKBIP-06 MIME tags, and NKBIP-08 `book::` search.
//!
//! Architecture:
//! - Progressive lazy tree loading (`fetch_publication_root` mounts the reader immediately;
//!   sections and nested `30040` sub-indexes hydrate on demand via batched parallel filters).
//! - Batched parallel section fetching: groups `(kind, author)` -> `.identifiers(d_tags)` and
//!   pinned/event-ID refs -> `.ids(...)`, hitting local DB, connected READ relays,
//!   `KNOWLEDGE_BASE` GOSSIP relays, and per-tag `relay_hint`s in parallel.
//! - Honors NKBIP-01 4th-element `event_id` version pinning (`auto-update: no | ask | yes`).
//! - Arbitrary-depth trees with explicit `MAX_TREE_DEPTH = 8` + `HashSet` cycle guards,
//!   true parent pointers, deduplicated progress computation (never >100%), and `revision`
//!   tracked in `PartialEq` so reactive views update deterministically.
//! - Reverse `#a` lookup (`fetch_containing_publications`) for standalone `30041` views.

use nostrblue_protocol::CompactSortExt;
use crate::stores::nostr_client::publish_options::PublishOptions;
use crate::stores::nostr_client::{self, FetchProfile, FetchTarget};
use crate::stores::relay;
use crate::utils::nip54::{
    extract_asciidoc_heading_title, normalize_wiki_dtag, KIND_WIKI_ARTICLE,
};
use crate::utils::nkbip06::{
    build_mime_filter_tag, extract_mime_from_event, generate_mime_tags, NostrMimeType,
    CATEGORY_ARTICLE, USE_PUBLICATION_CONTENT,
};
use crate::utils::nkbip08::{extract_book_wikilinks, BookReference};
use dioxus::prelude::ReadableExt;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr::nips::nip19::{Nip19Coordinate, Nip19Event, ToBech32};
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::time::Duration;

type StdResult<T, E> = std::result::Result<T, E>;

/// Kind 30040 — NKBIP-01 Publication Index
pub const KIND_INDEX: u16 = 30040;
/// Kind 30041 — NKBIP-01 Publication Content Section
pub const KIND_CONTENT: u16 = 30041;

/// Maximum nested `30040` tree traversal depth.
pub const MAX_TREE_DEPTH: usize = 8;

/// Maximum number of untrusted relay hints dialed ephemerally per publication/section fetch.
pub const MAX_PUBLICATION_RELAY_HINTS: usize = 6;

const PUBLICATION_CACHE_SIZE: usize = 150;
const SECTION_CACHE_SIZE: usize = 800;

/// Sanitize, deduplicate, and bound untrusted relay hints from remote `30040`
/// tags or `naddr` links before ephemeral dialing.
///
/// Rejects loopback, RFC1918, link-local, cloud metadata, IPv4-mapped private IPv6,
/// cleartext `ws://` clearnet URLs, unproxied `.onion` URLs, embedded credentials,
/// and user-blocked relays.
pub fn sanitize_publication_relay_hints(hints: &[String], max_count: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in hints {
        if out.len() >= max_count {
            break;
        }
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || relay::is_relay_blocked(trimmed)
            || !relay::coverage::is_connectable_public_relay_url(trimmed)
        {
            continue;
        }
        let key = trimmed.trim_end_matches('/').to_ascii_lowercase();
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    }
    out
}

/// Collect bounded, sanitized relay hints for a batch of [`SectionReference`]s.
///
/// When any referenced section lacks a valid explicit `relay_hint`, merges the
/// parent `kind:30040`'s `seen_on` relays and resolved author NIP-65 write relays
/// as fallbacks before deduplicating and capping at [`MAX_PUBLICATION_RELAY_HINTS`].
pub fn merge_section_fallback_relays(
    refs: &[SectionReference],
    parent_seen_on: &[String],
    author_write_relays: &[String],
) -> Vec<String> {
    let mut combined: Vec<String> = Vec::new();
    let mut needs_fallback = false;
    for r in refs {
        match r.relay_hint.as_deref() {
            Some(hint) => {
                let checked = sanitize_publication_relay_hints(&[hint.to_string()], 1);
                if let Some(valid) = checked.into_iter().next() {
                    combined.push(valid);
                } else {
                    needs_fallback = true;
                }
            }
            None => {
                needs_fallback = true;
            }
        }
    }
    if needs_fallback {
        combined.extend(parent_seen_on.iter().cloned());
        combined.extend(author_write_relays.iter().cloned());
    }
    sanitize_publication_relay_hints(&combined, MAX_PUBLICATION_RELAY_HINTS)
}

/// Publication display type (`type` tag).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PublicationType {
    #[default]
    Book,
    Illustrated,
    Magazine,
    Documentation,
    Academic,
    Blog,
}

impl PublicationType {
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "illustrated" => Self::Illustrated,
            "magazine" => Self::Magazine,
            "documentation" | "docs" => Self::Documentation,
            "academic" | "paper" => Self::Academic,
            "blog" => Self::Blog,
            _ => Self::Book,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Book => "book",
            Self::Illustrated => "illustrated",
            Self::Magazine => "magazine",
            Self::Documentation => "documentation",
            Self::Academic => "academic",
            Self::Blog => "blog",
        }
    }
}

/// NKBIP-01 `auto-update` policy for pinned section versions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AutoUpdate {
    #[default]
    No,
    Yes,
    Ask,
}

impl AutoUpdate {
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "yes" => Self::Yes,
            "ask" => Self::Ask,
            _ => Self::No,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Yes => "yes",
            Self::Ask => "ask",
            Self::No => "no",
        }
    }
}

/// Reference to a publication child section/sub-index (`a` or `e` tag).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SectionReference {
    /// Coordinate (`kind:pubkey:d`) or legacy 64-hex event ID.
    pub address: String,
    pub relay_hint: Option<String>,
    /// Optional 4th-element pinned event ID (NKBIP-01 version pinning).
    pub event_id: Option<String>,
}

/// Complete NKBIP-01 Publication Index metadata (`kind 30040`).
#[derive(Clone, Debug, PartialEq)]
pub struct PublicationIndex {
    pub event: NostrEvent,
    pub naddr: String,
    pub a_tag: String,
    pub d_tag: String,
    pub title: String,
    /// Primary author name (first `author` tag, kept for ergonomics).
    pub author: Option<String>,
    /// All `author` tags with optional 3rd-element role (e.g. `("Homer", Some("author"))`, `("Emily Wilson", Some("translator"))`).
    pub authors: Vec<(String, Option<String>)>,
    pub summary: Option<String>,
    pub cover_image: Option<String>,
    /// Optional Unix timestamp if `published_on` was numeric.
    pub published_on: Option<u64>,
    /// Raw `published_on` string (NKBIP-01 ISO 8601 `YYYY-MM-DD`, or numeric string).
    pub published_on_str: Option<String>,
    pub published_by: Option<String>,
    pub pub_type: PublicationType,
    pub auto_update: AutoUpdate,
    pub version: Option<String>,
    /// Source URL (`s` tag, with deprecated `source` tag fallback).
    pub source_url: Option<String>,
    /// First ISBN or `i` identifier (backward compat).
    pub isbn: Option<String>,
    /// All external `i` identifiers (`isbn:...`, `wikidata:...`, `openlibrary:...`, `gutenberg:...`).
    pub external_ids: Vec<String>,
    /// NKBIP-08 / NKBIP-01 title slug (`T` tag) and optional collection (`C` tag).
    pub title_slug: Option<String>,
    pub collection: Option<String>,
    pub topics: Vec<String>,
    /// Ordered list of child section/sub-index references.
    pub section_addresses: Vec<SectionReference>,
    /// Derivative work original author pubkey (`p` tag).
    pub original_author: Option<String>,
    /// Derivative work original coordinate or event ID (`A` or `E` tag).
    pub original_event: Option<String>,
    /// NKBIP-06 MIME type information.
    pub mime_type: Option<NostrMimeType>,
    /// Observed relay provenance (`seen_on` + coordinate hints).
    pub seen_on: Vec<String>,
}

/// Publication section or nested sub-index (`kind 30041`, `30040`, `30818`, `30817`, `30023`, or note).
#[derive(Clone, Debug, PartialEq)]
pub struct PublicationSection {
    pub event: NostrEvent,
    pub kind: u16,
    pub naddr: String,
    pub a_tag: String,
    pub d_tag: String,
    pub title: String,
    pub summary: Option<String>,
    pub author: Option<String>,
    pub content: String,
    pub wikilinks: Vec<String>,
    pub mime_type: Option<NostrMimeType>,
    /// True if this is a nested index (`kind 30040`) rather than leaf content.
    pub is_index: bool,
    /// Ordered child references (populated when `is_index == true`).
    pub child_addresses: Vec<SectionReference>,
    /// Pinned event ID requested by parent `a` tag (when present).
    pub pinned_event_id: Option<String>,
    /// True when `auto-update == "ask"` and a newer revision than the pinned event exists.
    pub has_newer_version: bool,
    /// Newer revision event available when `has_newer_version == true`.
    pub newer_event_id: Option<String>,
    /// Observed relay provenance.
    pub seen_on: Vec<String>,
}

/// Tree node for arbitrary-depth publication navigation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicationNode {
    pub address: String,
    pub title: String,
    pub parent: Option<String>,
    pub children: Vec<String>,
    pub is_leaf: bool,
    pub resolved: bool,
    pub depth: usize,
}

/// Progressive publication tree with true parent pointers, depth/cycle safety, and `revision`.
#[derive(Clone, Debug)]
pub struct PublicationTree {
    pub root: PublicationIndex,
    pub nodes: HashMap<String, PublicationNode>,
    pub sections: HashMap<String, PublicationSection>,
    pub bookmark: Option<String>,
    /// Monotonic revision bumped whenever nodes/sections resolve so `PartialEq` triggers UI updates.
    pub revision: u64,
}

impl PartialEq for PublicationTree {
    fn eq(&self, other: &Self) -> bool {
        self.root.event.id == other.root.event.id
            && self.bookmark == other.bookmark
            && self.revision == other.revision
            && self.sections.len() == other.sections.len()
            && self.nodes.len() == other.nodes.len()
    }
}

impl PublicationTree {
    pub fn new(root: PublicationIndex) -> Self {
        let mut nodes = HashMap::new();
        // Filter out self-loops (`section_ref.address == root.a_tag`) and duplicates so a
        // malformed index cannot overwrite the root node or duplicate TOC entries.
        let mut seen_root = HashSet::new();
        let root_children: Vec<String> = root
            .section_addresses
            .iter()
            .filter(|s| s.address != root.a_tag && seen_root.insert(s.address.as_str()))
            .map(|s| s.address.clone())
            .collect();
        let is_root_leaf = root_children.is_empty();
        nodes.insert(
            root.a_tag.clone(),
            PublicationNode {
                address: root.a_tag.clone(),
                title: root.title.clone(),
                parent: None,
                children: root_children,
                is_leaf: is_root_leaf,
                resolved: true,
                depth: 0,
            },
        );
        for (idx, section_ref) in root.section_addresses.iter().enumerate() {
            if section_ref.address == root.a_tag || nodes.contains_key(&section_ref.address) {
                continue;
            }
            let fallback_title = parse_coordinate_address(&section_ref.address)
                .map(|(_, _, d)| format_d_tag_as_title(&d))
                .unwrap_or_else(|| format!("Section {}", idx + 1));
            nodes.insert(
                section_ref.address.clone(),
                PublicationNode {
                    address: section_ref.address.clone(),
                    title: fallback_title,
                    parent: Some(root.a_tag.clone()),
                    children: vec![],
                    is_leaf: !section_ref.address.starts_with("30040:"),
                    resolved: false,
                    depth: 1,
                },
            );
        }
        Self {
            root,
            nodes,
            sections: HashMap::new(),
            bookmark: None,
            revision: 0,
        }
    }

    /// Resolve a fetched section into the tree and register any nested `30040` children
    /// (enforcing `MAX_TREE_DEPTH` and cycle guards).
    ///
    /// Idempotent when the identical event ID (with unchanged newer-version metadata) is
    /// already resolved: returns early without bumping `self.revision`.
    pub fn resolve_section(&mut self, section: PublicationSection) {
        let addr = section.a_tag.clone();
        let ev_hex = section.event.id.to_hex();

        // If the parent referenced this section by legacy raw event ID, alias its node cleanly.
        if !self.nodes.contains_key(&addr)
            && let Some(old_node) = self.nodes.remove(&ev_hex)
        {
            if let Some(ref p_addr) = old_node.parent
                && let Some(p_node) = self.nodes.get_mut(p_addr)
            {
                for c in &mut p_node.children {
                    if *c == ev_hex {
                        *c = addr.clone();
                    }
                }
            }
            let mut migrated = old_node;
            migrated.address = addr.clone();
            self.nodes.insert(addr.clone(), migrated);
        }

        // No-op if this exact resolved event is already stored, preventing redundant
        // `revision` bumps and reactive refetch loops.
        if self.sections.get(&addr).is_some_and(|existing| {
            existing.event.id == section.event.id
                && existing.has_newer_version == section.has_newer_version
                && existing.newer_event_id == section.newer_event_id
        }) && self.nodes.get(&addr).is_some_and(|n| n.resolved)
        {
            return;
        }

        let depth = self.nodes.get(&addr).map(|n| n.depth).unwrap_or(1);

        // Filter out self-loops, ancestor back-edges, and duplicates BEFORE setting
        // `node.children` / `node.is_leaf` so cyclic sub-indexes never appear expandable.
        let ancestors = self.ancestor_set_for(&addr);
        let mut seen_children = HashSet::new();
        let filtered_children: Vec<&SectionReference> =
            if section.is_index && depth < MAX_TREE_DEPTH {
                section
                    .child_addresses
                    .iter()
                    .filter(|c| {
                        c.address != addr
                            && !ancestors.contains(&c.address)
                            && seen_children.insert(c.address.as_str())
                    })
                    .collect()
            } else {
                Vec::new()
            };
        let child_addrs: Vec<String> = filtered_children
            .iter()
            .map(|c| c.address.clone())
            .collect();
        let is_leaf = !(section.is_index && !child_addrs.is_empty());

        if let Some(node) = self.nodes.get_mut(&addr) {
            node.title = section.title.clone();
            node.resolved = true;
            node.is_leaf = is_leaf;
            if section.is_index {
                node.children = child_addrs;
            }
        } else {
            self.nodes.insert(
                addr.clone(),
                PublicationNode {
                    address: addr.clone(),
                    title: section.title.clone(),
                    parent: Some(self.root.a_tag.clone()),
                    children: child_addrs,
                    is_leaf,
                    resolved: true,
                    depth,
                },
            );
        }

        // Register child nodes for filtered, cycle-safe nested `30040` sub-indexes.
        for (idx, child_ref) in filtered_children.into_iter().enumerate() {
            self.nodes
                .entry(child_ref.address.clone())
                .or_insert_with(|| {
                    let fallback_title = parse_coordinate_address(&child_ref.address)
                        .map(|(_, _, d)| format_d_tag_as_title(&d))
                        .unwrap_or_else(|| format!("Section {}", idx + 1));
                    PublicationNode {
                        address: child_ref.address.clone(),
                        title: fallback_title,
                        parent: Some(addr.clone()),
                        children: vec![],
                        is_leaf: !child_ref.address.starts_with("30040:"),
                        resolved: false,
                        depth: depth + 1,
                    }
                });
        }

        self.sections.insert(addr, section);
        self.revision = self.revision.saturating_add(1);
    }

    /// Return the set of addresses consisting of `address` itself and all of its ancestors
    /// up to the publication root, for cycle-safe TOC rendering and child filtering.
    pub fn ancestor_set_for(&self, address: &str) -> HashSet<String> {
        let mut set = self.ancestor_set(address);
        set.insert(address.to_string());
        if address != self.root.a_tag {
            set.insert(self.root.a_tag.clone());
        }
        set
    }

    fn ancestor_set(&self, start: &str) -> HashSet<String> {
        let mut set = HashSet::new();
        let mut cursor = Some(start.to_string());
        let mut hops = 0usize;
        while let Some(addr) = cursor {
            if hops > MAX_TREE_DEPTH + 2 || !set.insert(addr.clone()) {
                break;
            }
            cursor = self.nodes.get(&addr).and_then(|n| n.parent.clone());
            hops += 1;
        }
        set
    }

    /// Look up the parent coordinate of any node (`None` if root or direct child of root).
    pub fn parent_section_of(&self, address: &str) -> Option<PublicationSection> {
        let parent_addr = self.nodes.get(address)?.parent.as_ref()?;
        if parent_addr == &self.root.a_tag {
            return None;
        }
        self.sections.get(parent_addr).cloned()
    }

    /// Depth-first pre-order traversal of all navigable sections/leaves (cycle-safe, deduplicated).
    ///
    /// When a nested `30040` sub-index has resolved children, its children appear in reading
    /// order so Prev/Next and Continuous Flow walk cleanly across chapters!
    pub fn ordered_reading_addresses(&self) -> Vec<String> {
        let mut out = Vec::new();
        let mut visited = HashSet::new();
        visited.insert(self.root.a_tag.clone());
        self.collect_reading_order(&self.root.a_tag, 0, &mut visited, &mut out);
        out
    }

    fn collect_reading_order(
        &self,
        parent: &str,
        depth: usize,
        visited: &mut HashSet<String>,
        out: &mut Vec<String>,
    ) {
        if depth > MAX_TREE_DEPTH {
            return;
        }
        let Some(node) = self.nodes.get(parent) else {
            return;
        };
        for child in &node.children {
            if !visited.insert(child.clone()) {
                continue;
            }
            let has_loaded_children = self
                .nodes
                .get(child)
                .is_some_and(|c| !c.is_leaf && !c.children.is_empty());
            if has_loaded_children {
                self.collect_reading_order(child, depth + 1, visited, out);
            } else {
                out.push(child.clone());
            }
        }
    }

    /// Exact deduplicated reading progress `(current_1based, total, percent_0_to_100)`.
    pub fn progress_for(&self, current_addr: Option<&str>) -> (usize, usize, u32) {
        let ordered = self.ordered_reading_addresses();
        let total = ordered.len();
        if total == 0 {
            return (0, 0, 0);
        }
        let idx = current_addr
            .and_then(|addr| ordered.iter().position(|a| a == addr))
            .unwrap_or(0);
        let pct = (((idx + 1) as f64 / total as f64) * 100.0)
            .round()
            .clamp(0.0, 100.0) as u32;
        (idx + 1, total, pct)
    }

    /// Look up the `SectionReference` metadata (relay hint + pinned `event_id`) for an address.
    pub fn find_section_ref(&self, address: &str) -> Option<SectionReference> {
        if let Some(r) = self
            .root
            .section_addresses
            .iter()
            .find(|r| r.address == address)
        {
            return Some(r.clone());
        }
        for sec in self.sections.values() {
            if let Some(r) = sec.child_addresses.iter().find(|r| r.address == address) {
                return Some(r.clone());
            }
        }
        None
    }

    /// Collect parent `kind:30040` `seen_on` relay provenance for `address`
    /// (checking the direct parent sub-index first, then root `seen_on`).
    pub fn parent_seen_on_for(&self, address: &str) -> Vec<String> {
        let mut relays = Vec::new();
        if let Some(node) = self.nodes.get(address)
            && let Some(ref parent_addr) = node.parent
            && let Some(parent_sec) = self.sections.get(parent_addr)
        {
            for r in &parent_sec.seen_on {
                if !relays.contains(r) {
                    relays.push(r.clone());
                }
            }
        }
        for r in &self.root.seen_on {
            if !relays.contains(r) {
                relays.push(r.clone());
            }
        }
        relays
    }

    /// Display title for any address (resolved section title, else node fallback title).
    pub fn title_for(&self, address: &str) -> String {
        if let Some(sec) = self.sections.get(address) {
            return sec.title.clone();
        }
        if let Some(node) = self.nodes.get(address) {
            return node.title.clone();
        }
        parse_coordinate_address(address)
            .map(|(_, _, d)| format_d_tag_as_title(&d))
            .unwrap_or_else(|| "Section".to_string())
    }
}

/// Result returned by `publish_publication_section` containing canonical NKBIP-01 `a` tag info.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishedSectionRef {
    /// Canonical `"30041:<pubkey_hex>:<d_tag>"` coordinate for parent `30040` `a` tag.
    pub coordinate: String,
    /// Hex event ID for NKBIP-01 4th-element version pinning (`["a", coord, relay, event_id]`).
    pub event_id: String,
    /// Preferred write relay hint.
    pub relay_hint: Option<String>,
    /// Canonical NIP-19 `naddr` for the section.
    pub naddr: String,
}

/// Full NKBIP-01 metadata parameters for publishing a `kind 30040` publication index.
#[derive(Clone, Debug)]
pub struct PublicationIndexParams {
    pub title: String,
    pub identifier: Option<String>,
    pub summary: Option<String>,
    pub cover_image: Option<String>,
    pub pub_type: PublicationType,
    pub authors: Vec<(String, Option<String>)>,
    pub topics: Vec<String>,
    pub auto_update: AutoUpdate,
    pub version: Option<String>,
    pub external_ids: Vec<String>,
    pub source_url: Option<String>,
    pub published_on: Option<String>,
    pub published_by: Option<String>,
    pub collection: Option<String>,
    pub derivative_author_pubkey: Option<String>,
    pub derivative_source_coord: Option<String>,
    pub section_addresses: Vec<SectionReference>,
    pub publish_options: Option<PublishOptions>,
}

/// Combined search result supporting both `kind 30040` books/chapters AND `kind 30041` sections.
#[derive(Clone, Debug, PartialEq)]
pub enum PublicationSearchHit {
    Publication(Box<PublicationIndex>),
    Section(Box<PublicationSection>),
}

/// Publication index cache (keyed by canonical `a_tag`).
pub static PUBLICATIONS_CACHE: std::sync::LazyLock<
    std::sync::Mutex<LruCache<String, PublicationIndex>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(LruCache::new(
        NonZeroUsize::new(PUBLICATION_CACHE_SIZE).unwrap(),
    ))
});

/// Section cache (keyed strictly by canonical `a_tag`, holding latest known revision).
pub static SECTIONS_CACHE: std::sync::LazyLock<
    std::sync::Mutex<LruCache<String, PublicationSection>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(LruCache::new(
        NonZeroUsize::new(SECTION_CACHE_SIZE).unwrap(),
    ))
});

/// Isolated pinned-version section cache (keyed strictly by `event_id` hex).
pub static SECTIONS_BY_ID_CACHE: std::sync::LazyLock<
    std::sync::Mutex<LruCache<String, PublicationSection>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(LruCache::new(
        NonZeroUsize::new(SECTION_CACHE_SIZE).unwrap(),
    ))
});

pub fn get_cached_publication(a_tag: &str) -> Option<PublicationIndex> {
    PUBLICATIONS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(a_tag)
        .cloned()
}

/// Look up a cached publication by `naddr`, normalizing by `(kind, pubkey, d-tag)` so
/// relay-hinted `naddr1…` strings always hit the same entry.
pub fn get_cached_publication_by_naddr(naddr: &str) -> Option<PublicationIndex> {
    if let Ok(parsed) = crate::utils::nips::nip19::parse_naddr(naddr) {
        let canonical = format!("{}:{}:{}", parsed.kind, parsed.pubkey, parsed.identifier);
        if let Some(hit) = get_cached_publication(&canonical) {
            return Some(hit);
        }
    }
    let cache = PUBLICATIONS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .iter()
        .find(|(_, p)| p.naddr == naddr)
        .map(|(_, p)| p.clone())
}

pub fn cache_publication(publication: PublicationIndex) {
    crate::stores::event_cache::ingest_event(&publication.event);
    let mut cache = PUBLICATIONS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = cache.peek(&publication.a_tag)
        && existing.event.created_at > publication.event.created_at
    {
        return;
    }
    cache.put(publication.a_tag.clone(), publication);
}

pub fn cache_publications(publications: &[PublicationIndex]) {
    let mut cache = PUBLICATIONS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for pub_ in publications {
        crate::stores::event_cache::ingest_event(&pub_.event);
        if let Some(existing) = cache.peek(&pub_.a_tag)
            && existing.event.created_at > pub_.event.created_at
        {
            continue;
        }
        cache.put(pub_.a_tag.clone(), pub_.clone());
    }
}

pub fn get_cached_section(key: &str) -> Option<PublicationSection> {
    SECTIONS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(key)
        .cloned()
}

pub fn get_cached_section_by_id(event_id: &str) -> Option<PublicationSection> {
    SECTIONS_BY_ID_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(&event_id.to_ascii_lowercase())
        .cloned()
}

/// Verify that a Nostr event belongs to the referenced coordinate (`kind:pubkey:d`)
/// or matches a legacy raw 64-hex event ID reference.
fn event_matches_ref_address(ev: &NostrEvent, address: &str) -> bool {
    if let Some((kind, pk, d)) = parse_coordinate_address(address) {
        ev.kind.as_u16() == kind
            && ev.pubkey == pk
            && ev.tags.identifier().is_some_and(|ev_d| ev_d == d)
    } else {
        ev.id.to_hex().eq_ignore_ascii_case(address)
    }
}

/// Verify that a parsed section belongs to the referenced coordinate or legacy event ID.
pub fn section_matches_ref_address(sec: &PublicationSection, address: &str) -> bool {
    event_matches_ref_address(&sec.event, address)
}

/// Look up a cached section respecting NKBIP-01 `auto_update` version-pinning rules.
///
/// For `AutoUpdate::No` with a pinned `event_id`, ONLY returns the exact pinned event
/// from `SECTIONS_BY_ID_CACHE` (never silently serving a newer `a_tag` revision).
pub fn get_cached_section_for_ref(
    section_ref: &SectionReference,
    auto_update: AutoUpdate,
) -> Option<PublicationSection> {
    match (auto_update, section_ref.event_id.as_deref()) {
        (AutoUpdate::No, Some(pinned)) => get_cached_section_by_id(pinned)
            .filter(|s| section_matches_ref_address(s, &section_ref.address)),
        (AutoUpdate::Ask, Some(pinned)) => {
            let mut sec = get_cached_section_by_id(pinned)
                .filter(|s| section_matches_ref_address(s, &section_ref.address))?;
            if let Some(latest) = get_cached_section(&section_ref.address)
                && latest.event.id != sec.event.id
                && latest.event.created_at > sec.event.created_at
            {
                sec.has_newer_version = true;
                sec.newer_event_id = Some(latest.event.id.to_hex());
            }
            Some(sec)
        }
        _ => get_cached_section(&section_ref.address)
            .or_else(|| get_cached_section_by_id(&section_ref.address)),
    }
}

pub fn cache_section(section: PublicationSection) {
    crate::stores::event_cache::ingest_event(&section.event);
    let ev_hex = section.event.id.to_hex();
    SECTIONS_BY_ID_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(ev_hex, section.clone());
    let mut cache = SECTIONS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = cache.peek(&section.a_tag)
        && existing.event.created_at > section.event.created_at
    {
        return;
    }
    cache.put(section.a_tag.clone(), section);
}

pub fn cache_sections(sections: &[PublicationSection]) {
    for section in sections {
        cache_section(section.clone());
    }
}

pub fn get_all_cached_publications() -> Vec<PublicationIndex> {
    let cache = PUBLICATIONS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.iter().map(|(_, p)| p.clone()).collect()
}

pub fn has_cached_publications_snapshot() -> bool {
    !PUBLICATIONS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_empty()
}

pub fn clear_cache() {
    PUBLICATIONS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    SECTIONS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    SECTIONS_BY_ID_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Convert a d-tag slug to a human-readable fallback title.
fn format_d_tag_as_title(d_tag: &str) -> String {
    let segments: Vec<&str> = d_tag.split('-').collect();
    if segments.len() > 3
        && let Some(pos) = segments.iter().position(|&s| s == "bk" || s == "book")
    {
        let title_parts: Vec<&str> = segments[pos + 1..].to_vec();
        if !title_parts.is_empty() {
            return title_parts
                .iter()
                .map(|s| {
                    let mut chars = s.chars();
                    match chars.next() {
                        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
        }
    }
    segments
        .iter()
        .map(|s| {
            let mut chars = s.chars();
            match chars.next() {
                Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn build_hinted_naddr(kind: u16, pubkey: PublicKey, d_tag: &str, relays: &[String]) -> Option<String> {
    let coord = Coordinate::new(Kind::Custom(kind), pubkey).identifier(d_tag);
    let parsed_relays: Vec<RelayUrl> = relays
        .iter()
        .take(3)
        .filter_map(|r| RelayUrl::parse(r).ok())
        .collect();
    if parsed_relays.is_empty() {
        coord.to_bech32().ok()
    } else {
        Nip19Coordinate::new(coord, parsed_relays).to_bech32().ok()
    }
}

/// Parse a Kind `30040` event into a full NKBIP-01 [`PublicationIndex`].
pub fn parse_publication_index(event: &NostrEvent) -> Option<PublicationIndex> {
    if event.kind.as_u16() != KIND_INDEX {
        return None;
    }
    let d_tag = event.tags.identifier()?;
    let title = event
        .tags
        .iter()
        .find_map(|tag| {
            let slice = tag.as_slice();
            if slice.first().map(|s| s.as_str()) == Some("title") {
                slice.get(1).filter(|s| !s.trim().is_empty()).cloned()
            } else {
                None
            }
        })
        .unwrap_or_else(|| format_d_tag_as_title(&d_tag));

    let a_tag = format!("{}:{}:{}", KIND_INDEX, event.pubkey.to_hex(), d_tag);
    let mut seen_on = relay::hint_index::hints_for_event(&event.id);
    for h in relay::hint_index::hints_for_coordinate(&a_tag) {
        if !seen_on.contains(&h) {
            seen_on.push(h);
        }
    }
    let naddr = build_hinted_naddr(KIND_INDEX, event.pubkey, &d_tag, &seen_on)?;

    let section_addresses: Vec<SectionReference> = event
        .tags
        .iter()
        .filter_map(|tag| {
            let slice = tag.as_slice();
            match slice.first().map(|s| s.as_str()) {
                Some("a") => {
                    let address = slice.get(1)?.trim().to_string();
                    if address.is_empty() {
                        return None;
                    }
                    let relay_hint = slice
                        .get(2)
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let event_id = slice
                        .get(3)
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    Some(SectionReference {
                        address,
                        relay_hint,
                        event_id,
                    })
                }
                Some("e") => {
                    let address = slice.get(1)?.trim().to_string();
                    if address.is_empty() {
                        return None;
                    }
                    let relay_hint = slice
                        .get(2)
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    Some(SectionReference {
                        address,
                        relay_hint,
                        event_id: None,
                    })
                }
                _ => None,
            }
        })
        .collect();

    let mut authors: Vec<(String, Option<String>)> = Vec::new();
    let mut summary = None;
    let mut cover_image = None;
    let mut published_on: Option<u64> = None;
    let mut published_on_str: Option<String> = None;
    let mut published_by = None;
    let mut pub_type = PublicationType::default();
    let mut auto_update = AutoUpdate::default();
    let mut version = None;
    let mut source_url: Option<String> = None;
    let mut legacy_source_url: Option<String> = None;
    let mut external_ids: Vec<String> = Vec::new();
    let mut title_slug = None;
    let mut collection = None;
    let mut topics: Vec<String> = Vec::new();
    let mut original_author = None;
    let mut original_event = None;

    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        match slice.first().map(|s| s.as_str()) {
            Some("author") => {
                if let Some(name) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    let role = slice
                        .get(2)
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    authors.push((name.to_string(), role));
                }
            }
            Some("summary") => {
                summary = slice
                    .get(1)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
            Some("image") => {
                cover_image = slice
                    .get(1)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
            Some("published_on") => {
                if let Some(raw) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    published_on_str = Some(raw.to_string());
                    published_on = raw.parse::<u64>().ok();
                }
            }
            Some("published_by") => {
                published_by = slice
                    .get(1)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
            Some("type") => {
                if let Some(t) = slice.get(1) {
                    pub_type = PublicationType::from_str(t);
                }
            }
            Some("auto-update") => {
                if let Some(v) = slice.get(1) {
                    auto_update = AutoUpdate::from_str(v);
                }
            }
            Some("version") => {
                version = slice
                    .get(1)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
            Some("s") => {
                source_url = slice
                    .get(1)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
            Some("source") => {
                legacy_source_url = slice
                    .get(1)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
            Some("i") => {
                if let Some(id) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    external_ids.push(id.to_string());
                }
            }
            Some("T") => {
                title_slug = slice
                    .get(1)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
            Some("C") => {
                collection = slice
                    .get(1)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
            Some("t") => {
                if let Some(t) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty())
                    && !topics.iter().any(|x| x.eq_ignore_ascii_case(t))
                {
                    topics.push(t.to_string());
                }
            }
            Some("p") if original_author.is_none() => {
                original_author = slice
                    .get(1)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
            Some("A") | Some("E") if original_event.is_none() => {
                original_event = slice
                    .get(1)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
            _ => {}
        }
    }

    let author = authors.first().map(|(n, _)| n.clone());
    let isbn = external_ids
        .iter()
        .find(|id| id.to_ascii_lowercase().starts_with("isbn:"))
        .cloned()
        .or_else(|| external_ids.first().cloned());
    let mime_type = extract_mime_from_event(event);

    Some(PublicationIndex {
        event: event.clone(),
        naddr,
        a_tag,
        d_tag: d_tag.to_string(),
        title,
        author,
        authors,
        summary,
        cover_image,
        published_on,
        published_on_str,
        published_by,
        pub_type,
        auto_update,
        version,
        source_url: source_url.or(legacy_source_url),
        isbn,
        external_ids,
        title_slug,
        collection,
        topics,
        section_addresses,
        original_author,
        original_event,
        mime_type,
        seen_on,
    })
}

/// Parse any Nostr event referenced inside a `30040` publication (`30041`, nested `30040`,
/// `30818` wiki, `30817` custom NIP, `30023` long-form article, or regular note).
pub fn parse_publication_section(event: &NostrEvent) -> Option<PublicationSection> {
    let event_kind = event.kind.as_u16();
    let d_tag = event.tags.identifier();
    let title = event
        .tags
        .iter()
        .find_map(|tag| {
            let slice = tag.as_slice();
            if slice.first().map(|s| s.as_str()) == Some("title") {
                slice.get(1).filter(|s| !s.trim().is_empty()).cloned()
            } else {
                None
            }
        })
        .or_else(|| {
            event.tags.iter().find_map(|tag| {
                let slice = tag.as_slice();
                if slice.first().map(|s| s.as_str()) == Some("subject") {
                    slice.get(1).filter(|s| !s.trim().is_empty()).cloned()
                } else {
                    None
                }
            })
        })
        .or_else(|| {
            if matches!(event_kind, KIND_CONTENT | KIND_WIKI_ARTICLE) {
                extract_asciidoc_heading_title(&event.content)
            } else {
                None
            }
        })
        .or_else(|| d_tag.as_deref().map(format_d_tag_as_title))
        .or_else(|| {
            let content = event.content.trim();
            if !content.is_empty() {
                let first_line = content.lines().next().unwrap_or(content);
                Some(if first_line.len() > 80 {
                    let mut end = 80;
                    while !first_line.is_char_boundary(end) && end > 0 {
                        end -= 1;
                    }
                    format!("{}…", &first_line[..end])
                } else {
                    first_line.to_string()
                })
            } else {
                None
            }
        })?;

    let mut seen_on = relay::hint_index::hints_for_event(&event.id);
    let (a_tag, naddr) = if let Some(d) = d_tag.as_deref() {
        let a = format!("{}:{}:{}", event_kind, event.pubkey.to_hex(), d);
        for h in relay::hint_index::hints_for_coordinate(&a) {
            if !seen_on.contains(&h) {
                seen_on.push(h);
            }
        }
        let n = build_hinted_naddr(event_kind, event.pubkey, d, &seen_on)?;
        (a, n)
    } else {
        let event_id_hex = event.id.to_hex();
        let n = Nip19Event::new(event.id)
            .author(event.pubkey)
            .kind(event.kind)
            .to_bech32()
            .unwrap_or_else(|_| event_id_hex.clone());
        (event_id_hex, n)
    };

    let mut summary = None;
    let mut author = None;
    let mut wikilinks: Vec<String> = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        match slice.first().map(|s| s.as_str()) {
            Some("summary") => {
                summary = slice
                    .get(1)
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
            Some("author") => {
                if author.is_none() {
                    author = slice
                        .get(1)
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                }
            }
            Some("w") | Some("wikilink") => {
                if let Some(w) = slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty())
                    && !wikilinks.iter().any(|x| x == w)
                {
                    wikilinks.push(w.to_string());
                }
            }
            _ => {}
        }
    }

    let mime_type = extract_mime_from_event(event);
    let is_index = event_kind == KIND_INDEX;
    let child_addresses: Vec<SectionReference> = if is_index {
        event
            .tags
            .iter()
            .filter_map(|tag| {
                let slice = tag.as_slice();
                match slice.first().map(|s| s.as_str()) {
                    Some("a") => {
                        let address = slice.get(1)?.trim().to_string();
                        if address.is_empty() {
                            return None;
                        }
                        let relay_hint = slice
                            .get(2)
                            .map(|s| s.trim())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let event_id = slice
                            .get(3)
                            .map(|s| s.trim())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        Some(SectionReference {
                            address,
                            relay_hint,
                            event_id,
                        })
                    }
                    Some("e") => {
                        let address = slice.get(1)?.trim().to_string();
                        if address.is_empty() {
                            return None;
                        }
                        let relay_hint = slice
                            .get(2)
                            .map(|s| s.trim())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        Some(SectionReference {
                            address,
                            relay_hint,
                            event_id: None,
                        })
                    }
                    _ => None,
                }
            })
            .collect()
    } else {
        vec![]
    };

    Some(PublicationSection {
        event: event.clone(),
        kind: event_kind,
        naddr,
        a_tag,
        d_tag: d_tag.unwrap_or_default().to_string(),
        title,
        summary,
        author,
        content: event.content.clone(),
        wikilinks,
        mime_type,
        is_index,
        child_addresses,
        pinned_event_id: None,
        has_newer_version: false,
        newer_event_id: None,
        seen_on,
    })
}

/// Try to parse an address string as a NIP-01 coordinate (`kind:pubkey:d-tag`).
pub fn parse_coordinate_address(address: &str) -> Option<(u16, PublicKey, String)> {
    let parts: Vec<&str> = address.split(':').collect();
    if parts.len() < 3 {
        return None;
    }
    let kind = parts[0].parse::<u16>().ok()?;
    let pubkey = PublicKey::from_hex(parts[1]).ok()?;
    let d_tag = parts[2..].join(":");
    Some((kind, pubkey, d_tag))
}

/// Build batched Nostr filters for a slice of [`SectionReference`]s:
/// - Groups coordinate refs by `(kind, author)` into a single `.identifiers(d_tags)` filter per group.
/// - Groups pinned 4th-element `event_id`s and legacy `e`-tag hex IDs into a single `.ids(...)` filter.
pub fn sections_by_addresses_batched_filters(addresses: &[SectionReference]) -> Vec<Filter> {
    let mut coord_groups: HashMap<(u16, PublicKey), Vec<String>> = HashMap::new();
    let mut event_ids: Vec<EventId> = Vec::new();
    let mut seen_ids: HashSet<EventId> = HashSet::new();

    for r in addresses {
        if let Some((kind, pk, d_tag)) = parse_coordinate_address(&r.address) {
            let entry = coord_groups.entry((kind, pk)).or_default();
            if !entry.contains(&d_tag) {
                entry.push(d_tag);
            }
            if let Some(ref pinned) = r.event_id
                && let Ok(ev_id) = EventId::from_hex(pinned)
                && seen_ids.insert(ev_id)
            {
                event_ids.push(ev_id);
            }
        } else if let Ok(ev_id) = EventId::from_hex(&r.address)
            && seen_ids.insert(ev_id)
        {
            event_ids.push(ev_id);
        }
    }

    let mut filters: Vec<Filter> = Vec::new();
    for ((kind, pk), d_tags) in coord_groups {
        // Chunk large books (e.g., 100+ chapters) to keep relay filter payloads compact.
        for chunk in d_tags.chunks(100) {
            filters.push(
                Filter::new()
                    .kind(Kind::Custom(kind))
                    .author(pk)
                    .identifiers(chunk.to_vec()),
            );
        }
    }
    for chunk in event_ids.chunks(100) {
        filters.push(Filter::new().ids(chunk.to_vec()));
    }
    filters
}

/// Deduplicate raw kind `30040` events by `(pubkey, d-tag)` keeping newest `created_at`.
pub fn dedup_publication_events(events: Vec<NostrEvent>) -> Vec<PublicationIndex> {
    let mut latest: HashMap<(PublicKey, String), PublicationIndex> = HashMap::new();
    for ev in events {
        let Some(p) = parse_publication_index(&ev) else {
            continue;
        };
        let key = (p.event.pubkey, p.d_tag.clone());
        match latest.get(&key) {
            Some(prev) if prev.event.created_at >= p.event.created_at => {}
            _ => {
                latest.insert(key, p);
            }
        }
    }
    let mut out: Vec<PublicationIndex> = latest.into_values().collect();
    out.sort_compact_by_key(|p| std::cmp::Reverse(p.event.created_at));
    out
}

/// Fetch raw events across DB + connected READ relays + `KNOWLEDGE_BASE` GOSSIP relays + extra hints in parallel.
async fn fetch_events_with_kb(
    filters: Vec<Filter>,
    relay_hints: &[String],
    timeout: Duration,
) -> StdResult<Vec<NostrEvent>, String> {
    if filters.is_empty() {
        return Ok(Vec::new());
    }

    let db_and_read_futs = filters.iter().map(|f| {
        let f_clone = f.clone();
        async move {
            nostr_client::fetch_events_db_merge(f_clone, timeout)
                .await
                .unwrap_or_default()
        }
    });

    let kb_fut = async {
        let Some(client) = nostr_client::get_client() else {
            return Vec::new();
        };
        // Only built-in trusted KNOWLEDGE_BASE discovery relays enter the persistent
        // specialty GOSSIP pool; untrusted per-event / naddr relay hints are strictly
        // validated, capped, and dialed via bounded ephemeral connections so they
        // cannot trigger SSRF or permanently pollute the main relay pool.
        let safe_hints = sanitize_publication_relay_hints(relay_hints, MAX_PUBLICATION_RELAY_HINTS);
        let kb_urls_fut = relay::specialty::ensure_knowledge_relays_connected(
            &client,
            &[],
            Duration::from_secs(4),
        );
        let ephemeral_fut = async {
            if safe_hints.is_empty() {
                None
            } else {
                Some(relay::coverage::connect_ephemeral_relays_guarded(&client, &safe_hints).await)
            }
        };
        let (mut urls, ephemeral) = futures::future::join(kb_urls_fut, ephemeral_fut).await;
        if let Some(ref eph) = ephemeral {
            for u in &eph.connected {
                if let Ok(parsed) = RelayUrl::parse(u)
                    && !urls.contains(&parsed)
                {
                    urls.push(parsed);
                }
            }
        }
        let fetched = if urls.is_empty() {
            Vec::new()
        } else {
            let targets: Vec<(RelayUrl, Vec<Filter>)> = urls
                .into_iter()
                .map(|u| (u, filters.clone()))
                .collect();
            nostr_client::fetch(FetchTarget::Targeted(targets), FetchProfile::Discovery)
                .await
                .unwrap_or_default()
        };
        if let Some(eph) = ephemeral {
            eph.cleanup().await;
        }
        fetched
    };

    let (read_batches, kb_events) =
        futures::future::join(futures::future::join_all(db_and_read_futs), kb_fut).await;

    let mut combined = Vec::new();
    let mut seen = HashSet::new();
    for batch in read_batches {
        for ev in batch {
            if seen.insert(ev.id) {
                combined.push(ev);
            }
        }
    }
    for ev in kb_events {
        if seen.insert(ev.id) {
            combined.push(ev);
        }
    }
    Ok(combined)
}

/// Resolve NIP-65 write relays for authors referenced by `refs` that lack a valid
/// explicit `relay_hint` (plus optional `parent_author_hex` for legacy `e`-tag refs).
async fn resolve_section_author_write_relays(
    refs: &[SectionReference],
    parent_author_hex: Option<&str>,
) -> Vec<String> {
    const MAX_FALLBACK_AUTHORS: usize = 4;
    let mut author_hexes: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut any_missing_hint = false;

    for r in refs {
        let has_valid_hint = r.relay_hint.as_deref().is_some_and(|h| {
            !sanitize_publication_relay_hints(&[h.to_string()], 1).is_empty()
        });
        if has_valid_hint {
            continue;
        }
        any_missing_hint = true;
        if let Some((_, pk, _)) = parse_coordinate_address(&r.address) {
            let hex = pk.to_hex();
            if seen.insert(hex.clone()) {
                author_hexes.push(hex);
                if author_hexes.len() >= MAX_FALLBACK_AUTHORS {
                    break;
                }
            }
        }
    }
    if any_missing_hint
        && author_hexes.len() < MAX_FALLBACK_AUTHORS
        && let Some(parent_pk) = parent_author_hex.map(str::trim).filter(|s| !s.is_empty())
    {
        let lower = parent_pk.to_ascii_lowercase();
        if seen.insert(lower.clone()) {
            author_hexes.push(lower);
        }
    }
    if author_hexes.is_empty() {
        return Vec::new();
    }
    let futs = author_hexes.into_iter().map(|pk| async move {
        relay::coverage::resolve_user_relays(&pk, relay::coverage::RelayPurpose::Write).await
    });
    futures::future::join_all(futs)
        .await
        .into_iter()
        .flatten()
        .collect()
}

/// Batched parallel fetch of sections for `refs`, honoring `SECTIONS_CACHE`, `relay_hint`s,
/// NKBIP-01 4th-element `event_id` pinning, and `AutoUpdate` policy (`No` / `Ask` / `Yes`).
pub async fn fetch_sections_batch(
    refs: &[SectionReference],
    auto_update: AutoUpdate,
) -> StdResult<Vec<PublicationSection>, String> {
    fetch_sections_batch_with_fallback(refs, auto_update, &[], None).await
}

/// Batched parallel fetch of sections with optional parent `kind:30040` `seen_on`
/// and author fallback relays whenever a [`SectionReference`] omits `relay_hint`.
pub async fn fetch_sections_batch_with_fallback(
    refs: &[SectionReference],
    auto_update: AutoUpdate,
    parent_seen_on: &[String],
    parent_author_hex: Option<&str>,
) -> StdResult<Vec<PublicationSection>, String> {
    if refs.is_empty() {
        return Ok(Vec::new());
    }

    let mut resolved_map: HashMap<String, PublicationSection> = HashMap::new();
    let mut missing_refs: Vec<SectionReference> = Vec::new();

    for r in refs {
        // Check cache strictly honoring `auto_update` + pinned `event_id` isolation.
        let cached = get_cached_section_for_ref(r, auto_update);
        if let Some(mut sec) = cached {
            sec.pinned_event_id = r.event_id.clone();
            resolved_map.insert(r.address.clone(), sec);
        } else {
            missing_refs.push(r.clone());
        }
    }

    if !missing_refs.is_empty() {
        let filters = sections_by_addresses_batched_filters(&missing_refs);
        let author_write_relays =
            resolve_section_author_write_relays(&missing_refs, parent_author_hex).await;
        let relay_hints =
            merge_section_fallback_relays(&missing_refs, parent_seen_on, &author_write_relays);
        let events = fetch_events_with_kb(filters, &relay_hints, Duration::from_secs(10)).await?;

        // Index fetched events by event_id AND by newest per coordinate (NEVER `.first()`!).
        let mut by_event_id: HashMap<String, NostrEvent> = HashMap::new();
        let mut latest_by_coord: HashMap<String, NostrEvent> = HashMap::new();

        for ev in events {
            let id_hex = ev.id.to_hex();
            if let Some(d) = ev.tags.identifier() {
                let coord = format!("{}:{}:{}", ev.kind.as_u16(), ev.pubkey.to_hex(), d);
                match latest_by_coord.get(&coord) {
                    Some(prev) if prev.created_at >= ev.created_at => {}
                    _ => {
                        latest_by_coord.insert(coord, ev.clone());
                    }
                }
            }
            by_event_id.insert(id_hex, ev);
        }

        for r in &missing_refs {
            // Verify pinned event actually matches the referenced `(kind, pubkey, d)` coordinate
            // so a forged/mismatched `event_id` cannot inject unrelated content under another coordinate.
            let pinned_ev = r
                .event_id
                .as_deref()
                .and_then(|id| by_event_id.get(&id.to_ascii_lowercase()))
                .filter(|ev| event_matches_ref_address(ev, &r.address));
            let latest_ev = latest_by_coord
                .get(&r.address)
                .or_else(|| by_event_id.get(&r.address.to_ascii_lowercase()))
                .filter(|ev| event_matches_ref_address(ev, &r.address));

            // Cache both latest and pinned separately when available.
            if let Some(l) = latest_ev
                && let Some(l_sec) = parse_publication_section(l)
            {
                cache_section(l_sec);
            }

            let chosen = match auto_update {
                AutoUpdate::No => pinned_ev.or(latest_ev),
                AutoUpdate::Ask => pinned_ev.or(latest_ev),
                AutoUpdate::Yes => latest_ev.or(pinned_ev),
            };

            if let Some(ev) = chosen
                && let Some(mut sec) = parse_publication_section(ev)
            {
                sec.pinned_event_id = r.event_id.clone();
                if auto_update == AutoUpdate::Ask
                    && let (Some(p), Some(l)) = (pinned_ev, latest_ev)
                    && l.id != p.id
                    && l.created_at > p.created_at
                {
                    sec.has_newer_version = true;
                    sec.newer_event_id = Some(l.id.to_hex());
                }
                cache_section(sec.clone());
                resolved_map.insert(r.address.clone(), sec);
            }
        }
    }

    // Preserve the exact input ordering of `refs`.
    let mut ordered = Vec::new();
    for r in refs {
        if let Some(sec) = resolved_map.get(&r.address) {
            ordered.push(sec.clone());
        }
    }
    Ok(ordered)
}

/// Fetch a single section by address + optional pinned `event_id` and `relay_hint`, bypassing
/// pinned version when `force_latest == true` (for `auto-update: ask` "Load latest" CTA).
pub async fn fetch_single_section(
    section_ref: &SectionReference,
    auto_update: AutoUpdate,
    force_latest: bool,
) -> StdResult<Option<PublicationSection>, String> {
    fetch_single_section_with_fallback(section_ref, auto_update, force_latest, &[], None).await
}

/// Fetch a single section with parent `kind:30040` `seen_on` and author fallback relays
/// when `section_ref.relay_hint` is `None`.
pub async fn fetch_single_section_with_fallback(
    section_ref: &SectionReference,
    auto_update: AutoUpdate,
    force_latest: bool,
    parent_seen_on: &[String],
    parent_author_hex: Option<&str>,
) -> StdResult<Option<PublicationSection>, String> {
    if force_latest {
        let unpinned = SectionReference {
            address: section_ref.address.clone(),
            relay_hint: section_ref.relay_hint.clone(),
            event_id: None,
        };
        let refs_slice = std::slice::from_ref(&unpinned);
        let filters = sections_by_addresses_batched_filters(refs_slice);
        let author_write_relays =
            resolve_section_author_write_relays(refs_slice, parent_author_hex).await;
        let hints = merge_section_fallback_relays(refs_slice, parent_seen_on, &author_write_relays);
        let events = fetch_events_with_kb(filters, &hints, Duration::from_secs(10)).await?;
        let best = events.iter().max_by_key(|e| e.created_at);
        if let Some(ev) = best
            && let Some(sec) = parse_publication_section(ev)
        {
            cache_section(sec.clone());
            return Ok(Some(sec));
        }
        return Ok(None);
    }
    let list = fetch_sections_batch_with_fallback(
        std::slice::from_ref(section_ref),
        auto_update,
        parent_seen_on,
        parent_author_hex,
    )
    .await?;
    Ok(list.into_iter().next())
}

/// Fetch publications with pagination (DB + connected READ + `KNOWLEDGE_BASE` relays).
pub async fn fetch_publications(
    limit: usize,
    until: Option<u64>,
) -> StdResult<Vec<PublicationIndex>, String> {
    let mut filter = Filter::new().kind(Kind::Custom(KIND_INDEX)).limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    let events = fetch_events_with_kb(vec![filter], &[], Duration::from_secs(12)).await?;
    let publications = dedup_publication_events(events);
    cache_publications(&publications);
    Ok(publications)
}

/// Fetch publications by a list of authors (`Following` / `My Publications` lenses).
pub async fn fetch_publications_by_authors(
    authors: Vec<PublicKey>,
    limit: usize,
    until: Option<u64>,
) -> StdResult<Vec<PublicationIndex>, String> {
    if authors.is_empty() {
        return Ok(Vec::new());
    }

    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_INDEX))
        .authors(authors)
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    let events = fetch_events_with_kb(vec![filter], &[], Duration::from_secs(12)).await?;
    let publications = dedup_publication_events(events);
    cache_publications(&publications);
    Ok(publications)
}

/// Fetch publications matching a `#t` hashtag topic.
pub async fn fetch_publications_by_hashtag(
    tag: &str,
    limit: usize,
    until: Option<u64>,
) -> StdResult<Vec<PublicationIndex>, String> {
    let mut filter = Filter::new()
        .kind(Kind::Custom(KIND_INDEX))
        .hashtag(tag)
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    let events = fetch_events_with_kb(vec![filter], &[], Duration::from_secs(12)).await?;
    let publications = dedup_publication_events(events);
    cache_publications(&publications);
    Ok(publications)
}

/// Batch-fetch multiple `kind 30040` publications by coordinate list (used by NKBIP-04 Bookshelf!).
pub async fn fetch_publications_by_coordinates(
    coords: &[String],
) -> StdResult<Vec<PublicationIndex>, String> {
    if coords.is_empty() {
        return Ok(Vec::new());
    }
    let mut found: HashMap<String, PublicationIndex> = HashMap::new();
    let mut missing_by_author: HashMap<PublicKey, Vec<String>> = HashMap::new();

    for coord in coords {
        if let Some(cached) = get_cached_publication(coord) {
            found.insert(coord.clone(), cached);
            continue;
        }
        if let Some((kind, pk, d_tag)) = parse_coordinate_address(coord)
            && kind == KIND_INDEX
        {
            missing_by_author.entry(pk).or_default().push(d_tag);
        }
    }

    if !missing_by_author.is_empty() {
        let filters: Vec<Filter> = missing_by_author
            .into_iter()
            .map(|(pk, d_tags)| {
                Filter::new()
                    .kind(Kind::Custom(KIND_INDEX))
                    .author(pk)
                    .identifiers(d_tags)
            })
            .collect();
        let events = fetch_events_with_kb(filters, &[], Duration::from_secs(10)).await?;
        let parsed = dedup_publication_events(events);
        cache_publications(&parsed);
        for p in parsed {
            found.insert(p.a_tag.clone(), p);
        }
    }

    let mut ordered = Vec::new();
    for coord in coords {
        if let Some(p) = found.get(coord) {
            ordered.push(p.clone());
        }
    }
    Ok(ordered)
}

/// Fetch a single `kind 30040` publication by `naddr` (normalized cache + hinted + KB relays).
pub async fn fetch_publication_by_naddr(
    naddr: &str,
) -> StdResult<Option<PublicationIndex>, String> {
    if let Some(pub_) = get_cached_publication_by_naddr(naddr) {
        return Ok(Some(pub_));
    }
    let parsed = crate::utils::nips::nip19::parse_naddr(naddr)?;
    let identifier = parsed.identifier;
    if identifier.is_empty() {
        return Err("No identifier in naddr".to_string());
    }
    let safe_hints =
        sanitize_publication_relay_hints(&parsed.relay_hints, MAX_PUBLICATION_RELAY_HINTS);
    if let Ok(Some(event)) = nostr_client::fetch_event_by_coordinate_with_relays(
        parsed.kind,
        parsed.pubkey.clone(),
        identifier.clone(),
        safe_hints.clone(),
    )
    .await
        && let Some(pub_) = parse_publication_index(&event)
    {
        cache_publication(pub_.clone());
        return Ok(Some(pub_));
    }

    // Fallback directly to KNOWLEDGE_BASE relays + author NIP-65 write relays + sanitized naddr hints.
    let author_pk = PublicKey::from_hex(&parsed.pubkey).map_err(|e| format!("Invalid pubkey: {e}"))?;
    let filter = Filter::new()
        .kind(Kind::Custom(parsed.kind))
        .author(author_pk)
        .identifier(&identifier);
    let mut fallback_hints = safe_hints;
    if fallback_hints.len() < MAX_PUBLICATION_RELAY_HINTS {
        let author_writes = relay::coverage::resolve_user_relays(
            &parsed.pubkey,
            relay::coverage::RelayPurpose::Write,
        )
        .await;
        fallback_hints.extend(author_writes);
        fallback_hints =
            sanitize_publication_relay_hints(&fallback_hints, MAX_PUBLICATION_RELAY_HINTS);
    }
    let events = fetch_events_with_kb(vec![filter], &fallback_hints, Duration::from_secs(10)).await?;
    if let Some(best) = events.iter().max_by_key(|e| e.created_at)
        && let Some(pub_) = parse_publication_index(best)
    {
        cache_publication(pub_.clone());
        return Ok(Some(pub_));
    }
    Ok(None)
}

/// Progressive root loader: fetches ONLY the root `30040` index so `PublicationViewer`
/// mounts immediately without blocking on a 100-chapter book!
pub async fn fetch_publication_root(naddr: &str) -> StdResult<PublicationTree, String> {
    let publication = fetch_publication_by_naddr(naddr)
        .await?
        .ok_or("Publication not found")?;
    let mut tree = PublicationTree::new(publication.clone());
    // Seed any already-cached sections synchronously for instant 0ms paint.
    for r in &publication.section_addresses {
        if let Some(sec) = get_cached_section_for_ref(r, publication.auto_update) {
            tree.resolve_section(sec);
        }
    }
    Ok(tree)
}

/// Batch size used when hydrating unloaded chapters before exporting a publication.
pub const EXPORT_BATCH_SIZE: usize = 20;

/// Outcome report for full-publication export hydration.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportHydrationReport {
    pub total_leaves: usize,
    pub resolved_leaves: usize,
    pub missing_addresses: Vec<String>,
}

/// Collect unresolved reading-order references that have not been attempted yet.
pub fn collect_unresolved_refs(
    tree: &PublicationTree,
    attempted: &HashSet<String>,
) -> Vec<SectionReference> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for addr in tree.ordered_reading_addresses() {
        if tree.sections.contains_key(&addr)
            || attempted.contains(&addr)
            || !seen.insert(addr.clone())
        {
            continue;
        }
        let section_ref = tree
            .find_section_ref(&addr)
            .unwrap_or_else(|| SectionReference {
                address: addr.clone(),
                relay_hint: None,
                event_id: None,
            });
        out.push(section_ref);
    }
    out
}

/// Summarize how many reading-order leaves are currently resolved vs. missing.
pub fn summarize_export_hydration(tree: &PublicationTree) -> ExportHydrationReport {
    let ordered = tree.ordered_reading_addresses();
    let total_leaves = ordered.len();
    let mut resolved_leaves = 0usize;
    let mut missing_addresses = Vec::new();
    for addr in ordered {
        if tree.sections.contains_key(&addr) {
            resolved_leaves += 1;
        } else {
            missing_addresses.push(addr);
        }
    }
    ExportHydrationReport {
        total_leaves,
        resolved_leaves,
        missing_addresses,
    }
}

/// Iteratively hydrate every unresolved chapter/section (including nested `kind:30040`
/// sub-indexes and their children) into `tree` in bounded batches before exporting.
///
/// Invokes `on_progress(resolved_count, total_known_count)` initially and after each batch.
/// Stops promptly between batches when `should_cancel()` returns `true`.
pub async fn hydrate_tree_for_export<F, C>(
    tree: &mut PublicationTree,
    mut on_progress: F,
    mut should_cancel: C,
) -> ExportHydrationReport
where
    F: FnMut(usize, usize),
    C: FnMut() -> bool,
{
    // Seed any sections already cached locally (zero network round-trips).
    for _pass in 0..=MAX_TREE_DEPTH {
        let mut seeded_any = false;
        let ordered = tree.ordered_reading_addresses();
        for addr in ordered {
            if tree.sections.contains_key(&addr) {
                continue;
            }
            let section_ref = tree
                .find_section_ref(&addr)
                .unwrap_or_else(|| SectionReference {
                    address: addr.clone(),
                    relay_hint: None,
                    event_id: None,
                });
            if let Some(sec) = get_cached_section_for_ref(&section_ref, tree.root.auto_update) {
                tree.resolve_section(sec);
                seeded_any = true;
            }
        }
        if !seeded_any {
            break;
        }
    }

    let initial = summarize_export_hydration(tree);
    on_progress(initial.resolved_leaves, initial.total_leaves);

    let mut attempted: HashSet<String> = HashSet::new();
    for _pass in 0..=MAX_TREE_DEPTH {
        if should_cancel() {
            break;
        }
        let pending_refs = collect_unresolved_refs(tree, &attempted);
        if pending_refs.is_empty() {
            break;
        }
        for chunk in pending_refs.chunks(EXPORT_BATCH_SIZE) {
            if should_cancel() {
                break;
            }
            for r in chunk {
                attempted.insert(r.address.clone());
            }
            let mut parent_seen_on = tree.root.seen_on.clone();
            for r in chunk {
                for url in tree.parent_seen_on_for(&r.address) {
                    if !parent_seen_on.contains(&url) {
                        parent_seen_on.push(url);
                    }
                }
            }
            let root_author_hex = tree.root.event.pubkey.to_hex();
            if let Ok(fetched) = fetch_sections_batch_with_fallback(
                chunk,
                tree.root.auto_update,
                &parent_seen_on,
                Some(&root_author_hex),
            )
            .await
            {
                for sec in fetched {
                    tree.resolve_section(sec);
                }
            }
            let snap = summarize_export_hydration(tree);
            on_progress(snap.resolved_leaves, snap.total_leaves);
        }
    }

    summarize_export_hydration(tree)
}

/// Fetch root + batched first-level sections (eliminates the old N+1 sequential loop).
pub async fn fetch_publication_tree(naddr: &str) -> StdResult<PublicationTree, String> {
    let mut tree = fetch_publication_root(naddr).await?;
    let root_author_hex = tree.root.event.pubkey.to_hex();
    let sections = fetch_sections_batch_with_fallback(
        &tree.root.section_addresses,
        tree.root.auto_update,
        &tree.root.seen_on,
        Some(&root_author_hex),
    )
    .await?;
    for section in sections {
        tree.resolve_section(section);
    }
    Ok(tree)
}

/// Reverse `#a` lookup: find all parent `kind 30040` publications containing a `30041` section!
pub async fn fetch_containing_publications(
    section_a_tag: &str,
    limit: usize,
) -> StdResult<Vec<PublicationIndex>, String> {
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_INDEX))
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), section_a_tag)
        .limit(limit);
    let events = fetch_events_with_kb(vec![filter], &[], Duration::from_secs(8)).await?;
    let pubs = dedup_publication_events(events);
    cache_publications(&pubs);
    Ok(pubs)
}

/// Search publications AND sections using an NKBIP-08 `BookReference` filter and/or text query.
///
/// Fixes the 0-results bug where `parse_publication_index` dropped all `kind 30041` matches,
/// and adds NIP-50 + `KNOWLEDGE_BASE` relay fallback!
pub async fn search_publications_and_sections(
    text_query: Option<&str>,
    book_ref: Option<&BookReference>,
    limit: usize,
) -> StdResult<Vec<PublicationSearchHit>, String> {
    let mut filters: Vec<Filter> = Vec::new();
    if let Some(bref) = book_ref {
        filters.push(bref.to_filter(None).limit(limit));
        // Also query by normalized d-tag when title is present so books without explicit `T` tags match!
        if !bref.title.is_empty() {
            filters.push(
                Filter::new()
                    .kinds([Kind::Custom(KIND_INDEX), Kind::Custom(KIND_CONTENT)])
                    .identifier(&bref.title)
                    .limit(limit),
            );
        }
    }

    let search_text = text_query
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| book_ref.map(|b| b.display_text()));

    if let Some(ref q) = search_text {
        filters.push(
            Filter::new()
                .kinds([Kind::Custom(KIND_INDEX), Kind::Custom(KIND_CONTENT)])
                .search(q)
                .limit(limit),
        );
    }

    // Query connected + KNOWLEDGE_BASE + search relays in parallel.
    let mut search_urls: Vec<String> = Vec::new();
    if let Some(client) = nostr_client::get_client() {
        search_urls =
            crate::services::search::search_relays::get_connected_search_relays(&client).await;
    }
    let events = fetch_events_with_kb(filters, &search_urls, Duration::from_secs(10)).await?;

    let mut pubs_by_key: HashMap<(PublicKey, String), PublicationIndex> = HashMap::new();
    let mut secs_by_key: HashMap<(PublicKey, String), PublicationSection> = HashMap::new();

    for ev in events {
        match ev.kind.as_u16() {
            KIND_INDEX => {
                if let Some(p) = parse_publication_index(&ev) {
                    let key = (p.event.pubkey, p.d_tag.clone());
                    match pubs_by_key.get(&key) {
                        Some(prev) if prev.event.created_at >= p.event.created_at => {}
                        _ => {
                            pubs_by_key.insert(key, p);
                        }
                    }
                }
            }
            KIND_CONTENT => {
                if let Some(s) = parse_publication_section(&ev) {
                    let key = (s.event.pubkey, s.d_tag.clone());
                    match secs_by_key.get(&key) {
                        Some(prev) if prev.event.created_at >= s.event.created_at => {}
                        _ => {
                            secs_by_key.insert(key, s);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // Local cache fallback for instant responsiveness when search relays are sparse.
    if let Some(ref q) = search_text {
        let q_lower = q.to_lowercase();
        for p in get_all_cached_publications() {
            let matched = p.title.to_lowercase().contains(&q_lower)
                || p.d_tag.to_lowercase().contains(&q_lower)
                || p.summary
                    .as_deref()
                    .is_some_and(|s| s.to_lowercase().contains(&q_lower))
                || p.author
                    .as_deref()
                    .is_some_and(|a| a.to_lowercase().contains(&q_lower))
                || p.topics.iter().any(|t| t.to_lowercase().contains(&q_lower));
            if matched {
                pubs_by_key
                    .entry((p.event.pubkey, p.d_tag.clone()))
                    .or_insert(p);
            }
        }
    }

    let mut pub_list: Vec<PublicationIndex> = pubs_by_key.into_values().collect();
    pub_list.sort_compact_by_key(|p| std::cmp::Reverse(p.event.created_at));
    cache_publications(&pub_list);

    let mut sec_list: Vec<PublicationSection> = secs_by_key.into_values().collect();
    sec_list.sort_compact_by_key(|s| std::cmp::Reverse(s.event.created_at));
    cache_sections(&sec_list);

    let mut hits: Vec<PublicationSearchHit> = pub_list
        .into_iter()
        .map(|p| PublicationSearchHit::Publication(Box::new(p)))
        .chain(
            sec_list
                .into_iter()
                .map(|s| PublicationSearchHit::Section(Box::new(s))),
        )
        .collect();
    hits.truncate(limit);
    Ok(hits)
}

/// Search publications by query string (supports both plain NIP-50 text AND `book::` queries!).
pub async fn search_publications(
    query: &str,
    limit: usize,
) -> StdResult<Vec<PublicationIndex>, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let book_refs = extract_book_wikilinks(trimmed);
    let hits =
        search_publications_and_sections(Some(trimmed), book_refs.first(), limit).await?;
    Ok(hits
        .into_iter()
        .filter_map(|h| match h {
            PublicationSearchHit::Publication(p) => Some(*p),
            PublicationSearchHit::Section(_) => None,
        })
        .collect())
}

/// Build canonical NKBIP-01 / NKBIP-06 / NKBIP-08 tags for a `kind 30041`
/// publication section.
///
/// NKBIP-08 book identity tags (`C`/`T`/`c`/`s`/`v`) are emitted ONLY from the
/// section's own canonical `book_identity` metadata (or its own title slug when
/// standalone) — NEVER copied from outbound prose `book::` citations, which
/// would pollute global book resolution queries.
pub(crate) fn build_publication_section_tags(
    title: &str,
    content: &str,
    d_tag: &str,
    book_identity: Option<&BookReference>,
    publish_options: Option<&PublishOptions>,
) -> Vec<Tag> {
    let mut tags: Vec<Tag> = vec![
        Tag::identifier(d_tag),
        Tag::custom("title", vec![title.trim().to_string()]),
        Tag::custom("m", vec!["text/asciidoc".to_string()]),
        Tag::custom(
            "M",
            vec![build_mime_filter_tag(
                CATEGORY_ARTICLE,
                USE_PUBLICATION_CONTENT,
                true,
            )],
        ),
        Tag::custom("alt", vec![format!("Publication section: {}", title.trim())]),
    ];

    if let Some(meta) = book_identity {
        tags.extend(meta.to_tags());
    } else {
        let title_slug = normalize_wiki_dtag(title);
        if !title_slug.is_empty() {
            tags.push(Tag::custom("T", vec![title_slug]));
        }
    }

    // Emit relay-indexable `["w", normalized_slug]` backlink tags shared with `/wiki`!
    let mut emitted_w: HashSet<String> = HashSet::new();
    for link in crate::utils::nip54::extract_wikilinks(content) {
        let norm = normalize_wiki_dtag(&link.target);
        if !norm.is_empty() && emitted_w.insert(norm.clone()) {
            tags.push(Tag::custom("w", vec![norm]));
        }
    }

    if let Some(opts) = publish_options {
        tags.extend(opts.to_nostr_tags());
    }

    tags
}

/// Publish a NKBIP-01 section (`kind 30041`), returning canonical [`PublishedSectionRef`]
/// with `"30041:<pubkey>:<d>"` coordinate AND 4th-element `event_id` for version pinning!
pub async fn publish_publication_section(
    title: &str,
    content: &str,
    identifier: Option<&str>,
    publish_options: Option<&PublishOptions>,
) -> StdResult<PublishedSectionRef, String> {
    publish_publication_section_with_metadata(title, content, identifier, None, publish_options)
        .await
}

/// Publish a NKBIP-01 section (`kind 30041`) with explicit canonical NKBIP-08
/// book identity metadata (`C`/`T`/`c`/`s`/`v`) for the section itself.
pub async fn publish_publication_section_with_metadata(
    title: &str,
    content: &str,
    identifier: Option<&str>,
    book_identity: Option<&BookReference>,
    publish_options: Option<&PublishOptions>,
) -> StdResult<PublishedSectionRef, String> {
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer attached".to_string());
    }
    let d_tag = identifier
        .map(normalize_wiki_dtag)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| normalize_wiki_dtag(title));
    if d_tag.is_empty() {
        return Err("Section identifier could not be derived".to_string());
    }

    let tags = build_publication_section_tags(title, content, &d_tag, book_identity, publish_options);

    let builder = EventBuilder::new(Kind::Custom(KIND_CONTENT), content).tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("publication".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to sign section: {e}"))?;

    let write_relays = relay::get_write_relays();
    let relay_hint = write_relays.first().cloned();
    let coordinate = format!("{}:{}:{}", KIND_CONTENT, event.pubkey.to_hex(), d_tag);
    let naddr = build_hinted_naddr(KIND_CONTENT, event.pubkey, &d_tag, &write_relays)
        .unwrap_or_else(|| coordinate.clone());

    if let Some(mut sec) = parse_publication_section(&event) {
        sec.seen_on = write_relays;
        cache_section(sec);
    }

    Ok(PublishedSectionRef {
        coordinate,
        event_id: event.id.to_hex(),
        relay_hint,
        naddr,
    })
}

/// Build canonical NKBIP-01 tags for a `kind 30040` publication index, always
/// emitting `["version", ...]` with `"1"` as the default when omitted or blank.
pub(crate) fn build_publication_index_tags(
    params: &PublicationIndexParams,
    d_tag: &str,
    title: &str,
) -> Vec<Tag> {
    let title_slug = normalize_wiki_dtag(title);

    let mut tags: Vec<Tag> = vec![
        Tag::identifier(d_tag),
        Tag::custom("title", vec![title.to_string()]),
        Tag::custom("type", vec![params.pub_type.as_str().to_string()]),
        Tag::custom("auto-update", vec![params.auto_update.as_str().to_string()]),
        Tag::custom("alt", vec![format!("NKBIP-01 publication: {title}")]),
    ];
    if !title_slug.is_empty() {
        tags.push(Tag::custom("T", vec![title_slug]));
    }
    if let Some(ref coll) = params.collection
        && !coll.trim().is_empty()
    {
        tags.push(Tag::custom("C", vec![normalize_wiki_dtag(coll)]));
    }
    tags.extend(generate_mime_tags(KIND_INDEX));

    for (name, role) in &params.authors {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut vals = vec![trimmed.to_string()];
        if let Some(r) = role.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            vals.push(r.to_string());
        }
        tags.push(Tag::custom("author", vals));
    }
    if let Some(ref s) = params.summary
        && !s.trim().is_empty()
    {
        tags.push(Tag::custom("summary", vec![s.trim().to_string()]));
    }
    if let Some(ref img) = params.cover_image {
        let trimmed = img.trim();
        if nostrblue_protocol::validation::is_valid_http_url(trimmed) {
            tags.push(Tag::custom("image", vec![trimmed.to_string()]));
        }
    }
    let version_str = params
        .version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("1");
    tags.push(Tag::custom("version", vec![version_str.to_string()]));
    if let Some(ref src) = params.source_url {
        let trimmed = src.trim();
        if nostrblue_protocol::validation::is_valid_http_url(trimmed) {
            tags.push(Tag::custom("s", vec![trimmed.to_string()]));
        }
    }
    if let Some(ref pub_on) = params.published_on
        && !pub_on.trim().is_empty()
    {
        tags.push(Tag::custom("published_on", vec![pub_on.trim().to_string()]));
    }
    if let Some(ref pub_by) = params.published_by
        && !pub_by.trim().is_empty()
    {
        tags.push(Tag::custom("published_by", vec![pub_by.trim().to_string()]));
    }
    for ext_id in &params.external_ids {
        let trimmed = ext_id.trim();
        if !trimmed.is_empty() {
            tags.push(Tag::custom("i", vec![trimmed.to_string()]));
        }
    }
    if let Some(ref orig_pk) = params.derivative_author_pubkey
        && let Ok(pk) = PublicKey::parse(orig_pk.trim())
    {
        tags.push(Tag::custom("p", vec![pk.to_hex()]));
    }
    if let Some(ref orig_coord) = params.derivative_source_coord
        && !orig_coord.trim().is_empty()
    {
        let trimmed = orig_coord.trim();
        if trimmed.contains(':') {
            tags.push(Tag::custom("A", vec![trimmed.to_string()]));
        } else {
            tags.push(Tag::custom("E", vec![trimmed.to_string()]));
        }
    }
    for topic in &params.topics {
        let t = topic.trim();
        if !t.is_empty() {
            tags.push(Tag::hashtag(t));
        }
    }
    for section_ref in &params.section_addresses {
        let is_legacy_event_id = !section_ref.address.contains(':')
            && EventId::from_hex(&section_ref.address).is_ok();
        let mut tag_values = vec![section_ref.address.clone()];
        let relay = section_ref.relay_hint.as_deref().unwrap_or("");
        if is_legacy_event_id {
            if !relay.is_empty() {
                tag_values.push(relay.to_string());
            }
            tags.push(Tag::custom("e", tag_values));
        } else {
            if let Some(ref ev_id) = section_ref.event_id {
                tag_values.push(relay.to_string());
                tag_values.push(ev_id.clone());
            } else if !relay.is_empty() {
                tag_values.push(relay.to_string());
            }
            tags.push(Tag::custom("a", tag_values));
        }
    }
    if let Some(ref opts) = params.publish_options {
        tags.extend(opts.to_nostr_tags());
    }
    tags
}

/// Publish a full NKBIP-01 Publication Index (`kind 30040`), warming caches and returning
/// the canonical relay-hinted bech32 `naddr`.
pub async fn publish_publication_index_full(
    params: PublicationIndexParams,
) -> StdResult<String, String> {
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer attached".to_string());
    }
    let title = params.title.trim();
    if title.is_empty() {
        return Err("Title is required".to_string());
    }
    let d_tag = params
        .identifier
        .as_deref()
        .map(normalize_wiki_dtag)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| normalize_wiki_dtag(title));
    if d_tag.is_empty() {
        return Err("Identifier could not be derived from title".to_string());
    }
    let tags = build_publication_index_tags(&params, &d_tag, title);

    let builder = EventBuilder::new(Kind::Custom(KIND_INDEX), "").tags(tags);
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder)
        .await
        .map_err(|e| format!("Failed to sign publication: {e}"))?;

    let write_relays = relay::get_write_relays();
    let naddr = build_hinted_naddr(KIND_INDEX, event.pubkey, &d_tag, &write_relays)
        .ok_or("Failed to encode publication naddr")?;

    let published_event = event.clone();
    crate::stores::publish_queue::enqueue_and_await(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("publication".to_string()),
        None,
        HashMap::new(),
    )
    .await?;

    if let Some(mut parsed) = parse_publication_index(&published_event) {
        parsed.naddr = naddr.clone();
        parsed.seen_on = write_relays;
        cache_publication(parsed);
    }

    Ok(naddr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_publication_type_and_auto_update() {
        assert_eq!(PublicationType::from_str("docs"), PublicationType::Documentation);
        assert_eq!(PublicationType::from_str("academic"), PublicationType::Academic);
        assert_eq!(AutoUpdate::from_str("ask"), AutoUpdate::Ask);
        assert_eq!(AutoUpdate::from_str("yes"), AutoUpdate::Yes);
        assert_eq!(AutoUpdate::from_str("other"), AutoUpdate::No);
    }

    #[test]
    fn test_batched_filters_group_by_kind_and_author() {
        let pk = Keys::generate().public_key().to_hex();
        let refs = vec![
            SectionReference {
                address: format!("30041:{pk}:ch-1"),
                relay_hint: None,
                event_id: None,
            },
            SectionReference {
                address: format!("30041:{pk}:ch-2"),
                relay_hint: None,
                event_id: Some("a".repeat(64)),
            },
            SectionReference {
                address: "b".repeat(64),
                relay_hint: None,
                event_id: None,
            },
        ];
        // 2 coordinates from same (30041, pk) collapse into ONE filter + 1 batched .ids filter = 2 total!
        let filters = sections_by_addresses_batched_filters(&refs);
        assert_eq!(filters.len(), 2);
    }

    #[test]
    fn test_tree_progress_never_exceeds_100_and_breaks_cycles() {
        let keys = Keys::generate();
        let pk = keys.public_key().to_hex();
        let root_a = format!("30040:{pk}:book");
        let ch1 = format!("30040:{pk}:part-1");
        let sec1 = format!("30041:{pk}:sec-1");
        let sec2 = format!("30041:{pk}:sec-2");

        let root_ev = EventBuilder::new(Kind::Custom(KIND_INDEX), "")
            .tags([
                Tag::identifier("book"),
                Tag::custom("title", vec!["Book"]),
                Tag::custom("a", vec![ch1.clone()]),
            ])
            .finalize(&keys)
            .unwrap();
        let root = parse_publication_index(&root_ev).unwrap();
        let mut tree = PublicationTree::new(root);

        // Nested 30040 index containing sec1, sec2, AND a hostile cycle back to root_a!
        let part_ev = EventBuilder::new(Kind::Custom(KIND_INDEX), "")
            .tags([
                Tag::identifier("part-1"),
                Tag::custom("title", vec!["Part 1"]),
                Tag::custom("a", vec![sec1.clone()]),
                Tag::custom("a", vec![sec2.clone()]),
                Tag::custom("a", vec![root_a.clone()]),
            ])
            .finalize(&keys)
            .unwrap();
        tree.resolve_section(parse_publication_section(&part_ev).unwrap());

        let ordered = tree.ordered_reading_addresses();
        assert_eq!(ordered, vec![sec1.clone(), sec2.clone()]);
        assert_eq!(tree.progress_for(Some(&sec1)), (1, 2, 50));
        assert_eq!(tree.progress_for(Some(&sec2)), (2, 2, 100));
    }

    #[test]
    fn test_parse_full_nkbip01_metadata() {
        let keys = Keys::generate();
        let ev = EventBuilder::new(Kind::Custom(KIND_INDEX), "")
            .tags([
                Tag::identifier("odyssey"),
                Tag::custom("title", vec!["The Odyssey"]),
                Tag::custom("author", vec!["Homer", "author"]),
                Tag::custom("author", vec!["Emily Wilson", "translator"]),
                Tag::custom("s", vec!["https://example.org/odyssey"]),
                Tag::custom("i", vec!["isbn:9780393089059"]),
                Tag::custom("i", vec!["wikidata:Q35160"]),
                Tag::custom("published_on", vec!["2017-11-07"]),
                Tag::custom("auto-update", vec!["ask"]),
                Tag::custom("T", vec!["odyssey"]),
                Tag::custom("C", vec!["classics"]),
            ])
            .finalize(&keys)
            .unwrap();
        let parsed = parse_publication_index(&ev).unwrap();
        assert_eq!(parsed.authors.len(), 2);
        assert_eq!(parsed.authors[1], ("Emily Wilson".to_string(), Some("translator".to_string())));
        assert_eq!(parsed.source_url.as_deref(), Some("https://example.org/odyssey"));
        assert_eq!(parsed.external_ids.len(), 2);
        assert_eq!(parsed.published_on_str.as_deref(), Some("2017-11-07"));
        assert_eq!(parsed.auto_update, AutoUpdate::Ask);
    }

    #[test]
    fn test_export_hydration_collects_nested_30040_and_tracks_missing() {
        let keys = Keys::generate();
        let pk = keys.public_key().to_hex();
        let sub_idx = format!("30040:{pk}:part-1");
        let ch1 = format!("30041:{pk}:ch-1");
        let ch2 = format!("30041:{pk}:ch-2");
        let ch3 = format!("30041:{pk}:ch-3");

        let root_ev = EventBuilder::new(Kind::Custom(KIND_INDEX), "")
            .tags([
                Tag::identifier("full-book"),
                Tag::custom("title", vec!["Full Book"]),
                Tag::custom("a", vec![sub_idx.clone(), "wss://kb.example".to_string()]),
                Tag::custom("a", vec![ch3.clone()]),
            ])
            .finalize(&keys)
            .unwrap();
        let mut tree = PublicationTree::new(parse_publication_index(&root_ev).unwrap());

        // Pass 1: sub_idx and ch3 are unresolved; relay hint is preserved.
        let mut attempted = HashSet::new();
        let pass1 = collect_unresolved_refs(&tree, &attempted);
        assert_eq!(pass1.len(), 2);
        assert_eq!(pass1[0].address, sub_idx);
        assert_eq!(pass1[0].relay_hint.as_deref(), Some("wss://kb.example"));
        assert_eq!(pass1[1].address, ch3);
        for r in &pass1 {
            attempted.insert(r.address.clone());
        }

        // Resolve nested sub_idx (discovering ch1 and ch2) and ch1; leave ch2 & ch3 missing.
        let part_ev = EventBuilder::new(Kind::Custom(KIND_INDEX), "")
            .tags([
                Tag::identifier("part-1"),
                Tag::custom("title", vec!["Part 1"]),
                Tag::custom("a", vec![ch1.clone()]),
                Tag::custom("a", vec![ch2.clone()]),
            ])
            .finalize(&keys)
            .unwrap();
        tree.resolve_section(parse_publication_section(&part_ev).unwrap());

        let pass2 = collect_unresolved_refs(&tree, &attempted);
        assert_eq!(
            pass2.iter().map(|r| r.address.as_str()).collect::<Vec<_>>(),
            vec![ch1.as_str(), ch2.as_str()]
        );
        for r in &pass2 {
            attempted.insert(r.address.clone());
        }

        let ch1_ev = EventBuilder::new(Kind::Custom(KIND_CONTENT), "Chapter 1 body")
            .tags([
                Tag::identifier("ch-1"),
                Tag::custom("title", vec!["Chapter 1"]),
            ])
            .finalize(&keys)
            .unwrap();
        tree.resolve_section(parse_publication_section(&ch1_ev).unwrap());

        // Already-attempted missing chapters do not loop infinitely.
        assert!(collect_unresolved_refs(&tree, &attempted).is_empty());

        let report = summarize_export_hydration(&tree);
        assert_eq!(report.total_leaves, 3);
        assert_eq!(report.resolved_leaves, 1);
        assert_eq!(report.missing_addresses, vec![ch2, ch3]);
    }

    #[test]
    fn test_section_tags_never_copy_outbound_book_citations() {
        let prose = "As written in [[book::bible:genesis 1:1-3 | kjv]] and [[Nostr]].";

        // Standalone section citing Genesis 1:1-3 must NOT receive Genesis's C/T/c/s/v tags.
        let standalone_tags =
            build_publication_section_tags("Commentary Note", prose, "commentary-note", None, None);
        let tag_pairs: Vec<(String, String)> = standalone_tags
            .iter()
            .filter_map(|t| {
                let s = t.as_slice();
                Some((s.first()?.clone(), s.get(1)?.clone()))
            })
            .collect();
        assert!(tag_pairs.contains(&("T".to_string(), "commentary-note".to_string())));
        assert!(tag_pairs.contains(&("w".to_string(), "nostr".to_string())));
        assert!(!tag_pairs.iter().any(|(k, v)| k == "C" && v == "bible"));
        assert!(!tag_pairs.iter().any(|(k, v)| k == "T" && v == "genesis"));
        assert!(!tag_pairs.iter().any(|(k, v)| k == "c" && v == "1"));
        assert!(!tag_pairs.iter().any(|(k, v)| k == "s" && v == "1"));
        assert!(!tag_pairs.iter().any(|(k, v)| k == "v" && v == "kjv"));

        // Section with its own canonical book identity emits ONLY its own C/T/c/s/v tags.
        let own_meta = BookReference::new("My Commentary")
            .with_collection("essays")
            .with_chapter("2")
            .with_section("intro")
            .with_version("1-0");
        let book_tags = build_publication_section_tags(
            "Introduction",
            prose,
            "my-commentary-intro",
            Some(&own_meta),
            None,
        );
        let book_pairs: Vec<(String, String)> = book_tags
            .iter()
            .filter_map(|t| {
                let s = t.as_slice();
                Some((s.first()?.clone(), s.get(1)?.clone()))
            })
            .collect();
        assert!(book_pairs.contains(&("C".to_string(), "essays".to_string())));
        assert!(book_pairs.contains(&("T".to_string(), "my-commentary".to_string())));
        assert!(book_pairs.contains(&("c".to_string(), "2".to_string())));
        assert!(book_pairs.contains(&("s".to_string(), "intro".to_string())));
        assert!(book_pairs.contains(&("v".to_string(), "1-0".to_string())));
        assert!(!book_pairs.iter().any(|(k, v)| k == "C" && v == "bible"));
        assert!(!book_pairs.iter().any(|(k, v)| k == "T" && v == "genesis"));
    }

    #[test]
    fn test_sanitize_publication_relay_hints_rejects_ssrf_and_caps() {
        let raw = vec![
            "ws://127.0.0.1:8080".to_string(),
            "wss://169.254.169.254".to_string(),
            "ws://10.0.0.1".to_string(),
            "wss://[::ffff:127.0.0.1]".to_string(),
            "ws://public.example".to_string(),
            "wss://user:pass@relay.example.com".to_string(),
            "wss://relay1.example.com".to_string(),
            "wss://relay1.example.com/".to_string(),
            "wss://relay2.example.com".to_string(),
            "wss://relay3.example.com".to_string(),
            "wss://relay4.example.com".to_string(),
            "wss://relay5.example.com".to_string(),
            "wss://relay6.example.com".to_string(),
            "wss://relay7.example.com".to_string(),
        ];
        let safe = sanitize_publication_relay_hints(&raw, MAX_PUBLICATION_RELAY_HINTS);
        assert_eq!(safe.len(), MAX_PUBLICATION_RELAY_HINTS);
        assert_eq!(
            safe,
            vec![
                "wss://relay1.example.com",
                "wss://relay2.example.com",
                "wss://relay3.example.com",
                "wss://relay4.example.com",
                "wss://relay5.example.com",
                "wss://relay6.example.com",
            ]
        );
    }

    #[test]
    fn test_merge_section_fallback_relays_merges_parent_seen_on_and_author_writes() {
        let pk = Keys::generate().public_key().to_hex();
        let missing_hint = vec![SectionReference {
            address: format!("30041:{pk}:ch-1"),
            relay_hint: None,
            event_id: None,
        }];
        let merged = merge_section_fallback_relays(
            &missing_hint,
            &[
                "wss://parent.example.com".to_string(),
                "ws://127.0.0.1:7777".to_string(),
            ],
            &["wss://author-write.example.com".to_string()],
        );
        assert_eq!(
            merged,
            vec![
                "wss://parent.example.com".to_string(),
                "wss://author-write.example.com".to_string(),
            ]
        );

        // When every reference already carries a valid hint, skip unrelated fallback fan-out.
        let with_hint = vec![SectionReference {
            address: format!("30041:{pk}:ch-1"),
            relay_hint: Some("wss://explicit.example.com".to_string()),
            event_id: None,
        }];
        let explicit_only = merge_section_fallback_relays(
            &with_hint,
            &["wss://parent.example.com".to_string()],
            &["wss://author-write.example.com".to_string()],
        );
        assert_eq!(explicit_only, vec!["wss://explicit.example.com".to_string()]);
    }

    #[test]
    fn test_build_publication_index_tags_defaults_version_to_one() {
        let base_params = PublicationIndexParams {
            title: "Example Book".to_string(),
            identifier: Some("example-book".to_string()),
            summary: None,
            cover_image: None,
            pub_type: PublicationType::Book,
            authors: vec![],
            topics: vec![],
            auto_update: AutoUpdate::No,
            version: None,
            external_ids: vec![],
            source_url: None,
            published_on: None,
            published_by: None,
            collection: None,
            derivative_author_pubkey: None,
            derivative_source_coord: None,
            section_addresses: vec![],
            publish_options: None,
        };
        let tags_default = build_publication_index_tags(&base_params, "example-book", "Example Book");
        assert!(tags_default
            .iter()
            .any(|t| t.as_slice().first().map(String::as_str) == Some("version")
                && t.as_slice().get(1).map(String::as_str) == Some("1")));

        let mut blank_params = base_params.clone();
        blank_params.version = Some("   ".to_string());
        let tags_blank = build_publication_index_tags(&blank_params, "example-book", "Example Book");
        assert!(tags_blank
            .iter()
            .any(|t| t.as_slice().first().map(String::as_str) == Some("version")
                && t.as_slice().get(1).map(String::as_str) == Some("1")));

        let mut custom_params = base_params;
        custom_params.version = Some(" 2.1 ".to_string());
        let tags_custom = build_publication_index_tags(&custom_params, "example-book", "Example Book");
        assert!(tags_custom
            .iter()
            .any(|t| t.as_slice().first().map(String::as_str) == Some("version")
                && t.as_slice().get(1).map(String::as_str) == Some("2.1")));
    }

    #[test]
    fn test_parse_publication_section_extracts_asciidoc_heading_fallback() {
        let keys = Keys::generate();
        let ev_30041 = EventBuilder::new(
            Kind::Custom(KIND_CONTENT),
            "= Chapter One: Beginnings\n\nOnce upon a time.",
        )
        .tags([Tag::identifier("ch-1")])
        .finalize(&keys)
        .unwrap();
        let sec = parse_publication_section(&ev_30041).unwrap();
        assert_eq!(sec.title, "Chapter One: Beginnings");

        let ev_30818 = EventBuilder::new(
            Kind::Custom(KIND_WIKI_ARTICLE),
            "== Distributed Consensus\n\nDetails.",
        )
        .tags([Tag::identifier("distributed-consensus")])
        .finalize(&keys)
        .unwrap();
        let wiki_sec = parse_publication_section(&ev_30818).unwrap();
        assert_eq!(wiki_sec.title, "Distributed Consensus");
    }

    #[test]
    fn test_resolve_section_filters_self_loops_ancestors_and_avoids_redundant_revision_bumps() {
        let keys = Keys::generate();
        let pk = keys.public_key().to_hex();
        let root_a = format!("{KIND_INDEX}:{pk}:book");
        let pure_cycle_a = format!("{KIND_INDEX}:{pk}:cycle-only");
        let mixed_sub_a = format!("{KIND_INDEX}:{pk}:mixed-sub");
        let leaf_a = format!("{KIND_CONTENT}:{pk}:leaf-1");

        let root_ev = EventBuilder::new(Kind::Custom(KIND_INDEX), "")
            .tags([
                Tag::identifier("book"),
                Tag::custom("title", vec!["Book"]),
                Tag::custom("a", vec![pure_cycle_a.clone()]),
                Tag::custom("a", vec![mixed_sub_a.clone()]),
                Tag::custom("a", vec![root_a.clone()]),
            ])
            .finalize(&keys)
            .unwrap();
        let mut tree = PublicationTree::new(parse_publication_index(&root_ev).unwrap());
        assert_eq!(
            tree.nodes.get(&root_a).unwrap().children,
            vec![pure_cycle_a.clone(), mixed_sub_a.clone()]
        );

        // Sub-index whose ONLY children are a self-loop and a back-edge to root must become a leaf!
        let cycle_only_ev = EventBuilder::new(Kind::Custom(KIND_INDEX), "")
            .tags([
                Tag::identifier("cycle-only"),
                Tag::custom("title", vec!["Cycle Only"]),
                Tag::custom("a", vec![pure_cycle_a.clone()]),
                Tag::custom("a", vec![root_a.clone()]),
            ])
            .finalize(&keys)
            .unwrap();
        let cycle_only_sec = parse_publication_section(&cycle_only_ev).unwrap();
        tree.resolve_section(cycle_only_sec.clone());
        let cycle_node = tree.nodes.get(&pure_cycle_a).unwrap();
        assert!(cycle_node.children.is_empty());
        assert!(cycle_node.is_leaf);

        // Re-resolving the exact same section must NOT bump `revision`.
        let rev_before = tree.revision;
        tree.resolve_section(cycle_only_sec);
        assert_eq!(tree.revision, rev_before);

        // Sub-index with a valid child + self-loop + ancestor back-edge + duplicate retains only the valid child.
        let mixed_ev = EventBuilder::new(Kind::Custom(KIND_INDEX), "")
            .tags([
                Tag::identifier("mixed-sub"),
                Tag::custom("title", vec!["Mixed Sub"]),
                Tag::custom("a", vec![mixed_sub_a.clone()]),
                Tag::custom("a", vec![leaf_a.clone()]),
                Tag::custom("a", vec![root_a.clone()]),
                Tag::custom("a", vec![leaf_a.clone()]),
            ])
            .finalize(&keys)
            .unwrap();
        tree.resolve_section(parse_publication_section(&mixed_ev).unwrap());
        let mixed_node = tree.nodes.get(&mixed_sub_a).unwrap();
        assert_eq!(mixed_node.children, vec![leaf_a.clone()]);
        assert!(!mixed_node.is_leaf);
        assert!(tree.ancestor_set_for(&mixed_sub_a).contains(&root_a));
        assert!(tree.ancestor_set_for(&mixed_sub_a).contains(&mixed_sub_a));
    }

    #[test]
    fn test_build_publication_index_tags_emits_mime_version_and_preserves_pinned_refs() {
        let pk = Keys::generate().public_key().to_hex();
        let pinned_eid = "c".repeat(64);
        let coord = format!("{KIND_CONTENT}:{pk}:ch-1");
        let params = PublicationIndexParams {
            title: "Pinned Book".to_string(),
            identifier: Some("pinned-book".to_string()),
            summary: None,
            cover_image: None,
            pub_type: PublicationType::Book,
            authors: vec![],
            topics: vec![],
            auto_update: AutoUpdate::No,
            version: Some("1.2".to_string()),
            external_ids: vec![],
            source_url: None,
            published_on: None,
            published_by: None,
            collection: None,
            derivative_author_pubkey: None,
            derivative_source_coord: None,
            section_addresses: vec![SectionReference {
                address: coord.clone(),
                relay_hint: Some("wss://kb.example.com".to_string()),
                event_id: Some(pinned_eid.clone()),
            }],
            publish_options: None,
        };
        let tags = build_publication_index_tags(&params, "pinned-book", "Pinned Book");
        assert!(tags.iter().any(|t| t.as_slice() == ["version", "1.2"]));
        assert!(tags.iter().any(|t| t.as_slice().first().map(String::as_str) == Some("m")));
        assert!(tags.iter().any(|t| t.as_slice().first().map(String::as_str) == Some("M")));
        assert!(tags.iter().any(|t| {
            t.as_slice() == ["a", coord.as_str(), "wss://kb.example.com", pinned_eid.as_str()]
        }));
    }
}
