//! NKBIP-04 Public/Private Directories (Kind 30045)
//!
//! UNIX-style nested directory events modeled after NKBIP-01 kind `30040`:
//! - Kind `30045` addressable event with normalized `d` tag (NIP-54 rules)
//! - Optional `title` tag
//! - Ordered child `a` tags (addressable/replaceable children & nested `30045` subdirectories)
//!   and `e` tags (regular events), each with an optional human-readable label
//! - Optional NIP-44 encrypted JSON array of private `a`/`e` tags stored in `content`
//! - MUST NOT self-reference; tree traversal enforces cycle + depth guards
use crate::event::{build_naddr, tag_value};
use crate::format::safe_slice;
use crate::nips::nip54::normalize_wiki_dtag;
use crate::nkbips::nkbip06::generate_mime_tags;
use nostr::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// NKBIP-04 Directory event kind (addressable)
pub const KIND_DIRECTORY: u16 = 30045;
/// Standard well-known root directory `d` tag
pub const DIR_ROOT: &str = "root";
/// Standard well-known bookshelf directory `d` tag (NKBIP-01 / NKBIP-04)
pub const DIR_BOOK_COLLECTION: &str = "my-book-collection";
/// Maximum recursive traversal depth for nested directories
pub const MAX_DIRECTORY_DEPTH: usize = 8;

/// A single entry (file, publication, or nested subdirectory) inside a Kind 30045 directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DirectoryEntry {
    /// Addressable or replaceable child (`["a", "<kind>:<pubkey>:<d>", "<relay>", "<label>"]`)
    Address {
        coordinate: String,
        relay_hint: Option<String>,
        label: Option<String>,
        #[serde(default)]
        is_private: bool,
    },
    /// Non-replaceable child event (`["e", "<event_id>", "<relay>", "<pubkey>", "<label>"]`)
    Event {
        event_id: String,
        relay_hint: Option<String>,
        author_hint: Option<String>,
        label: Option<String>,
        #[serde(default)]
        is_private: bool,
    },
}

impl DirectoryEntry {
    /// Returns true if this entry points to a nested kind `30045` directory.
    pub fn is_subdirectory(&self) -> bool {
        self.target_kind() == Some(KIND_DIRECTORY)
    }

    /// Returns true if this entry points to an NKBIP-01 kind `30040` publication index.
    pub fn is_publication(&self) -> bool {
        self.target_kind() == Some(30040)
    }

    /// Returns true if this entry was decrypted from private `content`.
    pub fn is_private(&self) -> bool {
        match self {
            Self::Address { is_private, .. } | Self::Event { is_private, .. } => *is_private,
        }
    }

    /// Extract the numeric kind from an addressable entry (`"<kind>:<pubkey>:<d>"`).
    pub fn target_kind(&self) -> Option<u16> {
        match self {
            Self::Address { coordinate, .. } => coordinate.split(':').next()?.parse::<u16>().ok(),
            Self::Event { .. } => None,
        }
    }

    /// Return the primary target identifier (coordinate string or hex event ID).
    pub fn target_id(&self) -> &str {
        match self {
            Self::Address { coordinate, .. } => coordinate.as_str(),
            Self::Event { event_id, .. } => event_id.as_str(),
        }
    }

    /// Return the relay hint if present.
    pub fn relay_hint(&self) -> Option<&str> {
        match self {
            Self::Address { relay_hint, .. } | Self::Event { relay_hint, .. } => {
                relay_hint.as_deref()
            }
        }
    }

    /// Human-readable display label (falling back safely to d-tag or truncated ID).
    pub fn display_label(&self) -> String {
        match self {
            Self::Address {
                coordinate, label, ..
            } => {
                if let Some(lbl) = label.as_deref().filter(|s| !s.trim().is_empty()) {
                    return lbl.to_string();
                }
                if let Some(d_tag) = coordinate.splitn(3, ':').nth(2)
                    && !d_tag.is_empty()
                {
                    return d_tag.to_string();
                }
                let prefix = safe_slice(coordinate, 16);
                if prefix.len() < coordinate.len() {
                    format!("{prefix}…")
                } else {
                    coordinate.clone()
                }
            }
            Self::Event {
                event_id, label, ..
            } => {
                if let Some(lbl) = label.as_deref().filter(|s| !s.trim().is_empty()) {
                    return lbl.to_string();
                }
                let prefix = safe_slice(event_id, 12);
                if prefix.len() < event_id.len() {
                    format!("{prefix}…")
                } else {
                    event_id.clone()
                }
            }
        }
    }

    /// Convert to raw tag string array (used both for public event tags and private JSON array).
    pub fn to_raw_tag(&self) -> Vec<String> {
        match self {
            Self::Address {
                coordinate,
                relay_hint,
                label,
                ..
            } => {
                let mut v = vec!["a".to_string(), coordinate.clone()];
                let relay = relay_hint.as_deref().unwrap_or("");
                if let Some(lbl) = label.as_deref().filter(|s| !s.trim().is_empty()) {
                    v.push(relay.to_string());
                    v.push(lbl.to_string());
                } else if !relay.is_empty() {
                    v.push(relay.to_string());
                }
                v
            }
            Self::Event {
                event_id,
                relay_hint,
                author_hint,
                label,
                ..
            } => {
                let mut v = vec!["e".to_string(), event_id.clone()];
                let relay = relay_hint.as_deref().unwrap_or("");
                let author = author_hint.as_deref().unwrap_or("");
                if let Some(lbl) = label.as_deref().filter(|s| !s.trim().is_empty()) {
                    v.push(relay.to_string());
                    v.push(author.to_string());
                    v.push(lbl.to_string());
                } else if !author.is_empty() {
                    v.push(relay.to_string());
                    v.push(author.to_string());
                } else if !relay.is_empty() {
                    v.push(relay.to_string());
                }
                v
            }
        }
    }

    /// Convert to a `nostr::Tag` for publishing public entries.
    pub fn to_tag(&self) -> Tag {
        let raw = self.to_raw_tag();
        Tag::custom(raw[0].as_str(), raw[1..].to_vec())
    }
}

/// Parsed NKBIP-04 Kind 30045 directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Directory {
    /// Event ID (hex)
    pub event_id: String,
    /// Author pubkey (hex)
    pub pubkey: String,
    /// Directory identifier (`d` tag)
    pub d_tag: String,
    /// Display title (`title` tag, optional)
    pub title: Option<String>,
    /// Canonical coordinate `"30045:<pubkey>:<d_tag>"`
    pub coordinate: String,
    /// NIP-19 `naddr`
    pub naddr: String,
    /// Ordered entries (public tags, plus any decrypted private members merged in)
    pub entries: Vec<DirectoryEntry>,
    /// True when the raw event carried non-empty encrypted ciphertext in `content`
    pub has_encrypted_content: bool,
    /// Original ciphertext preserved verbatim so un-decryptable private members are never clobbered
    pub raw_encrypted_content: Option<String>,
    /// Created timestamp (seconds)
    pub created_at: u64,
}

impl Directory {
    /// Best human-readable display name (`title` tag, else `d_tag`).
    pub fn display_name(&self) -> &str {
        self.title
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.d_tag)
    }

    /// Return all child kind `30040` publication coordinates in order.
    pub fn publication_coordinates(&self) -> Vec<&str> {
        self.entries
            .iter()
            .filter(|e| e.is_publication())
            .map(DirectoryEntry::target_id)
            .collect()
    }

    /// Return all child kind `30045` subdirectory coordinates in order.
    pub fn subdirectory_coordinates(&self) -> Vec<&str> {
        self.entries
            .iter()
            .filter(|e| e.is_subdirectory())
            .map(DirectoryEntry::target_id)
            .collect()
    }
}

/// Recursive directory tree node with cycle/depth safety.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryTreeNode {
    pub coordinate: String,
    pub name: String,
    pub is_directory: bool,
    pub is_private: bool,
    pub target_kind: Option<u16>,
    pub depth: usize,
    pub children: Vec<DirectoryTreeNode>,
}

fn is_hex_64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Parse a raw string tag slice (`["a", ...]` or `["e", ...]`) into a `DirectoryEntry`,
/// enforcing the NKBIP-04 rule that a directory MUST NOT reference itself.
fn parse_raw_entry_tag(
    slice: &[String],
    self_coordinate: &str,
    self_event_id: &str,
    is_private: bool,
) -> Option<DirectoryEntry> {
    let kind = slice.first()?.as_str();
    match kind {
        "a" => {
            let coord = slice.get(1)?.trim();
            if coord.is_empty() || coord == self_coordinate {
                return None;
            }
            let relay_hint = slice
                .get(2)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let label = slice
                .get(3)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            Some(DirectoryEntry::Address {
                coordinate: coord.to_string(),
                relay_hint,
                label,
                is_private,
            })
        }
        "e" => {
            let ev_id = slice.get(1)?.trim();
            if ev_id.is_empty() || ev_id == self_event_id {
                return None;
            }
            let relay_hint = slice
                .get(2)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            // Per NKBIP-04 examples:
            // ["e", "<id>", "<relay>", "<pubkey-hex>", "<label>"]
            // Tolerate shorthand ["e", "<id>", "<relay>", "<label>"] when [3] is not a 64-hex pubkey.
            let third = slice.get(3).map(|s| s.trim()).filter(|s| !s.is_empty());
            let fourth = slice.get(4).map(|s| s.trim()).filter(|s| !s.is_empty());
            let (author_hint, label) = match (third, fourth) {
                (Some(t), Some(f)) => (Some(t.to_string()), Some(f.to_string())),
                (Some(t), None) if is_hex_64(t) => (Some(t.to_string()), None),
                (Some(t), None) => (None, Some(t.to_string())),
                (None, Some(f)) => (None, Some(f.to_string())),
                (None, None) => (None, None),
            };
            Some(DirectoryEntry::Event {
                event_id: ev_id.to_string(),
                relay_hint,
                author_hint,
                label,
                is_private,
            })
        }
        _ => None,
    }
}

/// Parse a Kind 30045 NKBIP-04 directory event.
pub fn parse_directory(event: &Event) -> Result<Directory, String> {
    if event.kind.as_u16() != KIND_DIRECTORY {
        return Err(format!(
            "Expected kind {}, got {}",
            KIND_DIRECTORY,
            event.kind.as_u16()
        ));
    }
    let pubkey = event.pubkey.to_hex();
    let event_id = event.id.to_hex();
    let d_tag = tag_value(event, "d")
        .filter(|d| !d.trim().is_empty())
        .ok_or("Missing required 'd' tag on directory event")?;
    let title = tag_value(event, "title").filter(|t| !t.trim().is_empty());
    let coordinate = format!("{}:{}:{}", KIND_DIRECTORY, pubkey, d_tag);
    let naddr = build_naddr(KIND_DIRECTORY, &pubkey, &d_tag).unwrap_or_default();

    let mut entries = Vec::new();
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if let Some(entry) = parse_raw_entry_tag(slice, &coordinate, &event_id, false) {
            entries.push(entry);
        }
    }

    let trimmed_content = event.content.trim();
    let has_encrypted_content = !trimmed_content.is_empty();
    let raw_encrypted_content = if has_encrypted_content {
        Some(event.content.clone())
    } else {
        None
    };

    Ok(Directory {
        event_id,
        pubkey,
        d_tag,
        title,
        coordinate,
        naddr,
        entries,
        has_encrypted_content,
        raw_encrypted_content,
        created_at: event.created_at.as_secs(),
    })
}

/// Parse decrypted NIP-44 private member JSON (`[["a", ...], ["e", ...]]`) into `DirectoryEntry` items.
pub fn parse_private_entries_json(
    plaintext_json: &str,
    self_coordinate: &str,
    self_event_id: &str,
) -> Result<Vec<DirectoryEntry>, String> {
    let raw_tags: Vec<Vec<String>> = serde_json::from_str(plaintext_json)
        .map_err(|e| format!("Invalid private directory member JSON: {}", e))?;
    Ok(raw_tags
        .iter()
        .filter_map(|tag| parse_raw_entry_tag(tag, self_coordinate, self_event_id, true))
        .collect())
}

/// Serialize private directory entries into the NKBIP-04 JSON array format ready for NIP-44 encryption.
pub fn serialize_private_entries_json(
    entries: &[DirectoryEntry],
    self_coordinate: Option<&str>,
) -> Result<String, String> {
    let raw_tags: Vec<Vec<String>> = entries
        .iter()
        .filter(|e| self_coordinate.is_none_or(|c| e.target_id() != c))
        .map(DirectoryEntry::to_raw_tag)
        .collect();
    serde_json::to_string(&raw_tags)
        .map_err(|e| format!("Failed to serialize private directory entries: {}", e))
}

/// Build the public Nostr tags for publishing a Kind 30045 directory event.
///
/// Normalizes `d_tag` per NIP-54, appends optional `title`, NKBIP-06 MIME tags,
/// and all non-self-referencing public entries.
pub fn build_directory_tags(
    d_tag: &str,
    title: Option<&str>,
    public_entries: &[DirectoryEntry],
    self_coordinate: Option<&str>,
) -> Vec<Tag> {
    let normalized_d = normalize_wiki_dtag(d_tag);
    let effective_d = if normalized_d.is_empty() {
        d_tag.trim().to_string()
    } else {
        normalized_d
    };
    let mut tags = vec![Tag::identifier(effective_d)];
    if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
        tags.push(Tag::custom("title", vec![t.to_string()]));
    }
    tags.extend(generate_mime_tags(KIND_DIRECTORY));
    for entry in public_entries {
        if self_coordinate.is_some_and(|c| entry.target_id() == c) {
            continue;
        }
        tags.push(entry.to_tag());
    }
    tags
}

/// Walk nested `30045` directories into a cycle-safe, depth-bounded tree.
pub fn build_directory_tree(
    root_coordinate: &str,
    directories: &HashMap<String, Directory>,
    max_depth: usize,
) -> Option<DirectoryTreeNode> {
    let mut visited = HashSet::new();
    build_tree_inner(root_coordinate, directories, 0, max_depth, &mut visited)
}

fn build_tree_inner(
    coordinate: &str,
    directories: &HashMap<String, Directory>,
    depth: usize,
    max_depth: usize,
    visited: &mut HashSet<String>,
) -> Option<DirectoryTreeNode> {
    if depth > max_depth || !visited.insert(coordinate.to_string()) {
        return None;
    }
    let dir = directories.get(coordinate)?;
    let mut children = Vec::new();
    for entry in &dir.entries {
        if entry.is_subdirectory() {
            let child_coord = entry.target_id();
            if let Some(subtree) =
                build_tree_inner(child_coord, directories, depth + 1, max_depth, visited)
            {
                children.push(subtree);
            } else if !visited.contains(child_coord) {
                children.push(DirectoryTreeNode {
                    coordinate: child_coord.to_string(),
                    name: entry.display_label(),
                    is_directory: true,
                    is_private: entry.is_private(),
                    target_kind: Some(KIND_DIRECTORY),
                    depth: depth + 1,
                    children: Vec::new(),
                });
            }
        } else {
            children.push(DirectoryTreeNode {
                coordinate: entry.target_id().to_string(),
                name: entry.display_label(),
                is_directory: false,
                is_private: entry.is_private(),
                target_kind: entry.target_kind(),
                depth: depth + 1,
                children: Vec::new(),
            });
        }
    }
    visited.remove(coordinate);
    Some(DirectoryTreeNode {
        coordinate: dir.coordinate.clone(),
        name: dir.display_name().to_string(),
        is_directory: true,
        is_private: false,
        target_kind: Some(KIND_DIRECTORY),
        depth,
        children,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_directory_rejects_self_reference_and_keeps_labels() {
        let keys = Keys::generate();
        let pk_hex = keys.public_key().to_hex();
        let self_coord = format!("30045:{}:my-book-collection", pk_hex);
        let pub_coord = format!("30040:{}:the-odyssey", pk_hex);
        let sub_coord = format!("30045:{}:classics", pk_hex);
        let note_id = "5c83da77af1dec6d7289834998ad7aafbd9e2191396d75ec3cc27f5a77226f36";

        let ev = EventBuilder::new(Kind::Custom(KIND_DIRECTORY), "")
            .tags([
                Tag::identifier(DIR_BOOK_COLLECTION),
                Tag::custom("title", vec!["My Bookshelf"]),
                // Self-reference MUST be ignored
                Tag::custom("a", vec![self_coord.as_str(), "wss://relay.example.com", "Self"]),
                Tag::custom("a", vec![pub_coord.as_str(), "wss://relay.example.com", "The Odyssey"]),
                Tag::custom("a", vec![sub_coord.as_str(), "wss://relay.example.com", "Classics"]),
                Tag::custom(
                    "e",
                    vec![note_id, "wss://relay.example.com", pk_hex.as_str(), "Reading Note"],
                ),
            ])
            .finalize(&keys)
            .unwrap();

        let dir = parse_directory(&ev).unwrap();
        assert_eq!(dir.d_tag, DIR_BOOK_COLLECTION);
        assert_eq!(dir.display_name(), "My Bookshelf");
        assert!(!dir.has_encrypted_content);
        assert_eq!(dir.entries.len(), 3);
        assert_eq!(dir.publication_coordinates(), vec![pub_coord.as_str()]);
        assert_eq!(dir.subdirectory_coordinates(), vec![sub_coord.as_str()]);
        assert_eq!(dir.entries[0].display_label(), "The Odyssey");
        assert_eq!(dir.entries[2].display_label(), "Reading Note");
    }

    #[test]
    fn test_private_entries_roundtrip() {
        let entries = vec![
            DirectoryEntry::Address {
                coordinate: "30040:aaaa:secret-book".into(),
                relay_hint: Some("wss://relay.example.com".into()),
                label: Some("Secret Book".into()),
                is_private: true,
            },
            DirectoryEntry::Event {
                event_id: "1234".into(),
                relay_hint: None,
                author_hint: None,
                label: None,
                is_private: true,
            },
        ];
        let json = serialize_private_entries_json(&entries, Some("30045:aaaa:root")).unwrap();
        let parsed = parse_private_entries_json(&json, "30045:aaaa:root", "ev0").unwrap();
        assert_eq!(parsed.len(), 2);
        assert!(parsed[0].is_private());
        assert_eq!(parsed[0].display_label(), "Secret Book");
        // Short event_id never panics in display_label!
        assert_eq!(parsed[1].display_label(), "1234");
    }

    #[test]
    fn test_directory_tree_cycle_guard() {
        let a_coord = "30045:pk:a".to_string();
        let b_coord = "30045:pk:b".to_string();
        let mut map = HashMap::new();
        map.insert(
            a_coord.clone(),
            Directory {
                event_id: "1".into(),
                pubkey: "pk".into(),
                d_tag: "a".into(),
                title: Some("A".into()),
                coordinate: a_coord.clone(),
                naddr: String::new(),
                entries: vec![DirectoryEntry::Address {
                    coordinate: b_coord.clone(),
                    relay_hint: None,
                    label: Some("B".into()),
                    is_private: false,
                }],
                has_encrypted_content: false,
                raw_encrypted_content: None,
                created_at: 1,
            },
        );
        map.insert(
            b_coord.clone(),
            Directory {
                event_id: "2".into(),
                pubkey: "pk".into(),
                d_tag: "b".into(),
                title: Some("B".into()),
                coordinate: b_coord.clone(),
                naddr: String::new(),
                entries: vec![DirectoryEntry::Address {
                    coordinate: a_coord.clone(),
                    relay_hint: None,
                    label: Some("A".into()),
                    is_private: false,
                }],
                has_encrypted_content: false,
                raw_encrypted_content: None,
                created_at: 2,
            },
        );

        let tree = build_directory_tree(&a_coord, &map, MAX_DIRECTORY_DEPTH).unwrap();
        assert_eq!(tree.name, "A");
        assert_eq!(tree.children.len(), 1);
        assert_eq!(tree.children[0].name, "B");
        assert!(tree.children[0].children.is_empty()); // Cycle back to A broken!
    }
}
