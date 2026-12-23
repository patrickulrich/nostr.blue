//! Directory Store — NKBIP-04 Public & Private Directories (`kind 30045`)
//!
//! Strictly implements NKBIP-04 kind `30045` nested directories (removing legacy
//! pre-spec kinds `30042–30044`):
//! - Public children via ordered `a` / `e` tags with optional human labels
//! - Private children via NIP-44 self-encrypted JSON array in `content`
//! - Non-destructive updates: preserves any un-decryptable ciphertext verbatim
//! - Standard `my-book-collection` bookshelf directory powering `/publications` Bookshelf lens
//!   and "Add to Bookshelf" actions.
#![allow(dead_code)]

use crate::stores::nostr_client::{self, FetchProfile, FetchTarget};
use crate::stores::publication_store::PublicationIndex;
use crate::stores::relay;
use crate::utils::nkbip04::{
    build_directory_tags, build_directory_tree, parse_directory, parse_private_entries_json,
    serialize_private_entries_json, Directory, DirectoryEntry, DirectoryTreeNode,
    DIR_BOOK_COLLECTION, KIND_DIRECTORY, MAX_DIRECTORY_DEPTH,
};
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::time::Duration;

type StdResult<T, E> = std::result::Result<T, E>;

const DIRECTORY_CACHE_SIZE: usize = 200;

/// RAII guard guaranteeing `LOADING_DIRECTORY` resets on early return/cancel.
struct ResetDirectoryLoading;
impl Drop for ResetDirectoryLoading {
    fn drop(&mut self) {
        *LOADING_DIRECTORY.write() = false;
    }
}

/// Directory cache keyed by canonical coordinate (`"30045:<pubkey>:<d>"`).
pub static DIRECTORIES_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, Directory>>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(LruCache::new(
            NonZeroUsize::new(DIRECTORY_CACHE_SIZE).unwrap(),
        ))
    });

/// Signed-in user's NKBIP-04 `my-book-collection` bookshelf directory (cleared at logout).
pub static BOOKSHELF_DIRECTORY: GlobalSignal<Option<Directory>> = GlobalSignal::new(|| None);
/// Loading state (not cleared at logout).
pub static LOADING_DIRECTORY: GlobalSignal<bool> = GlobalSignal::new(|| false);
/// Initialization flag (cleared at logout).
pub static DIRECTORY_STORE_INITIALIZED: GlobalSignal<bool> = GlobalSignal::new(|| false);

pub fn get_cached_directory(coordinate: &str) -> Option<Directory> {
    DIRECTORIES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(coordinate)
        .cloned()
}

pub fn cache_directory(directory: Directory) {
    let mut cache = DIRECTORIES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = cache.peek(&directory.coordinate)
        && existing.created_at > directory.created_at
    {
        return;
    }
    cache.put(directory.coordinate.clone(), directory);
}

pub fn cache_directories(directories: &[Directory]) {
    let mut cache = DIRECTORIES_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for dir in directories {
        if let Some(existing) = cache.peek(&dir.coordinate)
            && existing.created_at > dir.created_at
        {
            continue;
        }
        cache.put(dir.coordinate.clone(), dir.clone());
    }
}

pub fn clear_cache() {
    DIRECTORIES_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    *BOOKSHELF_DIRECTORY.write() = None;
    *DIRECTORY_STORE_INITIALIZED.write() = false;
}

/// Check reactively whether a publication coordinate (`"30040:<pk>:<d>"`) is in the user's bookshelf.
pub fn is_publication_in_bookshelf(publication_a_tag: &str) -> bool {
    BOOKSHELF_DIRECTORY
        .read()
        .as_ref()
        .is_some_and(|dir| {
            dir.entries
                .iter()
                .any(|e| e.target_id() == publication_a_tag)
        })
}

/// Attempt NIP-44 self-decryption of private entries when `dir.pubkey == current_user`.
///
/// If decryption fails (or the directory belongs to another user), `dir.raw_encrypted_content`
/// stays intact so subsequent saves never destroy undecryptable private members.
pub async fn try_decrypt_directory_entries(dir: &mut Directory) -> bool {
    let Some(ref ciphertext) = dir.raw_encrypted_content else {
        return false;
    };
    if !*nostr_client::HAS_SIGNER.peek() {
        return false;
    }
    let Ok(my_pk) = nostr_client::get_cached_pubkey() else {
        return false;
    };
    if my_pk.to_hex() != dir.pubkey {
        return false;
    }
    let Some(signer) = crate::stores::signer::get_signer() else {
        return false;
    };
    let nostr_signer = signer.as_nostr_signer();
    match nostr_signer.nip44_decrypt(&my_pk, ciphertext).await {
        Ok(plaintext) => {
            match parse_private_entries_json(&plaintext, &dir.coordinate, &dir.event_id) {
                Ok(private_entries) => {
                    // Replace any previously merged private entries to avoid duplicates.
                    dir.entries.retain(|e| !e.is_private());
                    dir.entries.extend(private_entries);
                    true
                }
                Err(e) => {
                    log::warn!("NKBIP-04 private JSON parse failed for {}: {}", dir.coordinate, e);
                    false
                }
            }
        }
        Err(e) => {
            log::debug!("NKBIP-04 NIP-44 decrypt skipped for {}: {}", dir.coordinate, e);
            false
        }
    }
}

async fn fetch_directory_events_with_kb(
    filter: Filter,
    relay_hints: &[String],
) -> StdResult<Vec<NostrEvent>, String> {
    let mut combined = nostr_client::fetch_events_db_merge(filter.clone(), Duration::from_secs(8))
        .await
        .unwrap_or_default();

    if let Some(client) = nostr_client::get_client() {
        let mut urls = relay::specialty::ensure_knowledge_relays_connected(
            &client,
            relay_hints,
            Duration::from_secs(4),
        )
        .await;
        for h in relay_hints {
            if let Ok(u) = RelayUrl::parse(h)
                && !urls.contains(&u)
            {
                urls.push(u);
            }
        }
        let targets: Vec<(RelayUrl, Vec<Filter>)> = urls
            .into_iter()
            .map(|url| (url, vec![filter.clone()]))
            .collect();
        if !targets.is_empty()
            && let Ok(extra) =
                nostr_client::fetch(FetchTarget::Targeted(targets), FetchProfile::Discovery).await
        {
            combined.extend(extra);
        }
    }

    let mut seen = HashSet::new();
    combined.retain(|e| seen.insert(e.id));
    Ok(combined)
}

/// Fetch a single kind `30045` directory by `(pubkey, d_tag)` with optional relay hints.
pub async fn fetch_directory_by_coordinate(
    pubkey: PublicKey,
    d_tag: &str,
    relay_hints: &[String],
) -> StdResult<Option<Directory>, String> {
    let coord = format!("{}:{}:{}", KIND_DIRECTORY, pubkey.to_hex(), d_tag);
    if let Some(cached) = get_cached_directory(&coord) {
        return Ok(Some(cached));
    }
    let filter = Filter::new()
        .kind(Kind::Custom(KIND_DIRECTORY))
        .author(pubkey)
        .identifier(d_tag);
    let events = fetch_directory_events_with_kb(filter, relay_hints).await?;
    let Some(latest) = events.iter().max_by_key(|e| e.created_at) else {
        return Ok(None);
    };
    let mut dir = parse_directory(latest)?;
    try_decrypt_directory_entries(&mut dir).await;
    cache_directory(dir.clone());
    Ok(Some(dir))
}

/// Fetch a kind `30045` directory by NIP-19 `naddr`.
pub async fn fetch_directory_by_naddr(naddr: &str) -> StdResult<Option<Directory>, String> {
    let parsed = crate::utils::nips::nip19::parse_naddr(naddr)?;
    if parsed.kind != KIND_DIRECTORY {
        return Err(format!("Expected kind 30045 directory, got {}", parsed.kind));
    }
    let pk = PublicKey::from_hex(&parsed.pubkey).map_err(|e| format!("Invalid pubkey: {e}"))?;
    fetch_directory_by_coordinate(pk, &parsed.identifier, &parsed.relay_hints).await
}

/// Fetch all kind `30045` directories authored by `pubkey_hex` (deduped by newest per `d` tag).
pub async fn fetch_directories_by_author(pubkey_hex: &str) -> StdResult<Vec<Directory>, String> {
    let pubkey = PublicKey::from_hex(pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;
    *LOADING_DIRECTORY.write() = true;
    let _reset = ResetDirectoryLoading;

    let filter = Filter::new()
        .kind(Kind::Custom(KIND_DIRECTORY))
        .author(pubkey)
        .limit(100);
    let events = fetch_directory_events_with_kb(filter, &[]).await?;
    let mut latest_by_d: HashMap<String, NostrEvent> = HashMap::new();
    for ev in events {
        let Some(d) = ev.tags.identifier() else {
            continue;
        };
        match latest_by_d.get(&d) {
            Some(prev) if prev.created_at >= ev.created_at => {}
            _ => {
                latest_by_d.insert(d, ev);
            }
        }
    }

    let mut dirs = Vec::new();
    for ev in latest_by_d.into_values() {
        if let Ok(mut dir) = parse_directory(&ev) {
            try_decrypt_directory_entries(&mut dir).await;
            cache_directory(dir.clone());
            dirs.push(dir);
        }
    }
    dirs.sort_by_key(|d| std::cmp::Reverse(d.created_at));
    Ok(dirs)
}

/// Load the signed-in user's NKBIP-04 `my-book-collection` bookshelf directory (and nested shelves).
pub async fn fetch_user_bookshelf() -> StdResult<Option<Directory>, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Ok(None);
    }
    let pk = nostr_client::get_cached_pubkey()?;
    *LOADING_DIRECTORY.write() = true;
    let _reset = ResetDirectoryLoading;

    let dirs = fetch_directories_by_author(&pk.to_hex()).await?;
    let shelf = dirs
        .into_iter()
        .find(|d| d.d_tag == DIR_BOOK_COLLECTION);
    *BOOKSHELF_DIRECTORY.write() = shelf.clone();
    *DIRECTORY_STORE_INITIALIZED.write() = true;
    Ok(shelf)
}

/// Recursively resolve nested kind `30045` subdirectories up to `MAX_DIRECTORY_DEPTH`
/// with strict cycle protection, returning a [`DirectoryTreeNode`].
pub async fn fetch_directory_subtree(
    root: &Directory,
    max_depth: usize,
) -> (DirectoryTreeNode, HashMap<String, Directory>) {
    let bounded_depth = max_depth.min(MAX_DIRECTORY_DEPTH);
    let mut map: HashMap<String, Directory> = HashMap::new();
    map.insert(root.coordinate.clone(), root.clone());

    let mut frontier: Vec<String> = root
        .subdirectory_coordinates()
        .into_iter()
        .map(str::to_string)
        .collect();
    let mut visited: HashSet<String> = HashSet::new();
    visited.insert(root.coordinate.clone());

    for _depth in 0..bounded_depth {
        let next_coords: Vec<String> = frontier
            .into_iter()
            .filter(|c| visited.insert(c.clone()))
            .collect();
        if next_coords.is_empty() {
            break;
        }
        // Group subdirectories by author for batched `.identifiers(...)` queries.
        let mut by_author: HashMap<PublicKey, Vec<String>> = HashMap::new();
        let mut next_frontier = Vec::new();
        for coord in &next_coords {
            if let Some(cached) = get_cached_directory(coord) {
                for sub in cached.subdirectory_coordinates() {
                    next_frontier.push(sub.to_string());
                }
                map.insert(cached.coordinate.clone(), cached);
                continue;
            }
            let parts: Vec<&str> = coord.splitn(3, ':').collect();
            if parts.len() == 3
                && parts[0] == "30045"
                && let Ok(pk) = PublicKey::from_hex(parts[1])
            {
                by_author.entry(pk).or_default().push(parts[2].to_string());
            }
        }
        for (pk, d_tags) in by_author {
            let filter = Filter::new()
                .kind(Kind::Custom(KIND_DIRECTORY))
                .author(pk)
                .identifiers(d_tags);
            if let Ok(events) = fetch_directory_events_with_kb(filter, &[]).await {
                let mut latest: HashMap<String, NostrEvent> = HashMap::new();
                for ev in events {
                    if let Some(d) = ev.tags.identifier() {
                        match latest.get(&d) {
                            Some(prev) if prev.created_at >= ev.created_at => {}
                            _ => {
                                latest.insert(d, ev);
                            }
                        }
                    }
                }
                for ev in latest.into_values() {
                    if let Ok(mut dir) = parse_directory(&ev) {
                        try_decrypt_directory_entries(&mut dir).await;
                        for sub in dir.subdirectory_coordinates() {
                            next_frontier.push(sub.to_string());
                        }
                        cache_directory(dir.clone());
                        map.insert(dir.coordinate.clone(), dir);
                    }
                }
            }
        }
        frontier = next_frontier;
    }

    let tree = build_directory_tree(&root.coordinate, &map, bounded_depth).unwrap_or(
        DirectoryTreeNode {
            coordinate: root.coordinate.clone(),
            name: root.display_name().to_string(),
            is_directory: true,
            is_private: false,
            target_kind: Some(KIND_DIRECTORY),
            depth: 0,
            children: Vec::new(),
        },
    );
    (tree, map)
}

/// Publish a NKBIP-04 Kind `30045` directory event.
///
/// - Public entries are emitted as ordered `a` / `e` tags.
/// - Private entries are NIP-44 self-encrypted into `content` as JSON `[["a",...], ...]`.
/// - If `private_entries` is empty and `preserved_ciphertext` is `Some(...)`, the original
///   un-decryptable ciphertext is preserved verbatim so private items are never lost.
pub async fn publish_directory(
    d_tag: &str,
    title: Option<&str>,
    public_entries: &[DirectoryEntry],
    private_entries: &[DirectoryEntry],
    preserved_ciphertext: Option<&str>,
) -> StdResult<Directory, String> {
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("No signer attached".to_string());
    }
    let my_pk = nostr_client::get_cached_pubkey()?;
    let norm_d = crate::utils::nip54::normalize_wiki_dtag(d_tag);
    let effective_d = if norm_d.is_empty() {
        d_tag.trim().to_string()
    } else {
        norm_d
    };
    let self_coord = format!("{}:{}:{}", KIND_DIRECTORY, my_pk.to_hex(), effective_d);

    let content = if !private_entries.is_empty() {
        let json = serialize_private_entries_json(private_entries, Some(&self_coord))?;
        let signer = crate::stores::signer::get_signer()
            .ok_or("No signer available")?
            .as_nostr_signer();
        signer
            .nip44_encrypt(&my_pk, &json)
            .await
            .map_err(|e| format!("Failed to encrypt private directory entries: {e}"))?
    } else if let Some(cipher) = preserved_ciphertext {
        cipher.to_string()
    } else {
        String::new()
    };

    let mut tags = build_directory_tags(&effective_d, title, public_entries, Some(&self_coord));
    tags.push(Tag::custom(
        "alt",
        vec![format!(
            "NKBIP-04 directory: {}",
            title.unwrap_or(&effective_d)
        )],
    ));

    let builder = EventBuilder::new(Kind::Custom(KIND_DIRECTORY), content).tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("directory".to_string()),
    )
    .await
    .map_err(|e| format!("Failed to publish directory: {e}"))?;

    crate::stores::event_cache::ingest_event(&event);
    let mut parsed = parse_directory(&event)?;
    if !private_entries.is_empty() {
        parsed.entries.extend(private_entries.iter().cloned());
    }
    cache_directory(parsed.clone());
    if parsed.d_tag == DIR_BOOK_COLLECTION {
        *BOOKSHELF_DIRECTORY.write() = Some(parsed.clone());
    }
    Ok(parsed)
}

/// Add or remove a Kind `30040` publication in the signed-in user's NKBIP-04
/// `my-book-collection` bookshelf directory. Returns `Ok(true)` if added, `Ok(false)` if removed.
pub async fn toggle_publication_in_bookshelf(
    publication: &PublicationIndex,
    private: bool,
) -> StdResult<bool, String> {
    if !*nostr_client::HAS_SIGNER.read() {
        return Err("Sign in to manage your bookshelf".to_string());
    }

    let current = match BOOKSHELF_DIRECTORY.peek().clone() {
        Some(dir) => Some(dir),
        None => fetch_user_bookshelf().await?,
    };

    let mut public_entries: Vec<DirectoryEntry> = Vec::new();
    let mut private_entries: Vec<DirectoryEntry> = Vec::new();
    let mut preserved_ciphertext: Option<String> = None;
    let mut title = Some("My Bookshelf".to_string());

    if let Some(dir) = current {
        title = dir.title.clone().or(title);
        for e in &dir.entries {
            if e.is_private() {
                private_entries.push(e.clone());
            } else {
                public_entries.push(e.clone());
            }
        }
        if private_entries.is_empty() && dir.has_encrypted_content {
            // Ciphertext could not be decrypted; preserve it verbatim if we only touch public entries.
            preserved_ciphertext = dir.raw_encrypted_content.clone();
        }
    }

    let already_in_public = public_entries
        .iter()
        .any(|e| e.target_id() == publication.a_tag);
    let already_in_private = private_entries
        .iter()
        .any(|e| e.target_id() == publication.a_tag);

    let added = if already_in_public || already_in_private {
        public_entries.retain(|e| e.target_id() != publication.a_tag);
        private_entries.retain(|e| e.target_id() != publication.a_tag);
        false
    } else {
        if private && preserved_ciphertext.is_some() {
            return Err(
                "Cannot add private entry while existing private bookshelf entries could not be decrypted."
                    .to_string(),
            );
        }
        let entry = DirectoryEntry::Address {
            coordinate: publication.a_tag.clone(),
            relay_hint: publication.seen_on.first().cloned(),
            label: Some(publication.title.clone()),
            is_private: private,
        };
        if private {
            private_entries.push(entry);
        } else {
            public_entries.push(entry);
        }
        true
    };

    publish_directory(
        DIR_BOOK_COLLECTION,
        title.as_deref(),
        &public_entries,
        &private_entries,
        preserved_ciphertext.as_deref(),
    )
    .await?;

    Ok(added)
}

/// Collect all publication coordinates referenced directly by `root` and any resolved nested shelves.
pub fn collect_bookshelf_publication_coords(
    root: &Directory,
    all_dirs: &HashMap<String, Directory>,
) -> Vec<String> {
    let mut coords: Vec<String> = Vec::new();
    let mut seen_coords: HashSet<String> = HashSet::new();
    let mut visited_dirs: HashSet<String> = HashSet::new();
    let mut stack: Vec<(String, usize)> = vec![(root.coordinate.clone(), 0)];

    while let Some((dir_coord, depth)) = stack.pop() {
        if depth > MAX_DIRECTORY_DEPTH || !visited_dirs.insert(dir_coord.clone()) {
            continue;
        }
        let dir = if dir_coord == root.coordinate {
            Some(root)
        } else {
            all_dirs.get(&dir_coord)
        };
        if let Some(d) = dir {
            for entry in &d.entries {
                if entry.is_publication() {
                    let target = entry.target_id().to_string();
                    if seen_coords.insert(target.clone()) {
                        coords.push(target);
                    }
                } else if entry.is_subdirectory() {
                    stack.push((entry.target_id().to_string(), depth + 1));
                }
            }
        }
    }
    coords
}
