//! Directory Store — NKBIP-04 Public & Private Directories (`kind 30045`)
//!
//! Strictly implements NKBIP-04 kind `30045` nested directories (removing legacy
//! pre-spec kinds `30042–30044`):
//! - Public children via ordered `a` / `e` tags with optional human labels
//! - Private children via NIP-44 self-encrypted JSON array in `content`
//! - Non-destructive updates: preserves any un-decryptable ciphertext verbatim
//! - Standard `my-book-collection` bookshelf directory powering `/publications` Bookshelf lens
//!   and "Add to Bookshelf" actions.

use nostrblue_protocol::CompactSortExt;
use crate::stores::auth_store;
use crate::stores::nostr_client::{self, RelayPageOutcome};
use crate::stores::publication_store::PublicationIndex;
use crate::stores::relay;
use crate::utils::nkbip04::{
    build_directory_tree, parse_directory, parse_private_entries_json,
    serialize_private_entries_json, Directory, DirectoryEntry, DirectoryTreeNode,
    DIR_BOOK_COLLECTION, KIND_DIRECTORY, MAX_DIRECTORY_DEPTH,
};
use dioxus::prelude::*;
use lru::LruCache;
use nostr::event::Event as NostrEvent;
use nostr_sdk::prelude::*;
use nostrblue_protocol::nkbips::nkbip04::build_directory_tags_exact;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::LazyLock;
use std::time::Duration;

static BOOKSHELF_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));

type StdResult<T, E> = std::result::Result<T, E>;

const DIRECTORY_CACHE_SIZE: usize = 200;

/// Fan-out budgets for recursive NKBIP-04 directory subtree resolution (`fetch_directory_subtree`).
pub const MAX_TOTAL_DIRECTORIES: usize = 64;
pub const MAX_FRONTIER_WIDTH: usize = 32;
pub const MAX_DTAGS_PER_AUTHOR: usize = 32;

/// Deduplicate and bound a BFS frontier against `visited`, `MAX_FRONTIER_WIDTH`, and
/// the remaining total directory budget.
pub(crate) fn cap_directory_frontier(
    frontier: Vec<String>,
    visited: &mut HashSet<String>,
    remaining_dir_budget: usize,
) -> Vec<String> {
    let cap = MAX_FRONTIER_WIDTH.min(remaining_dir_budget);
    let mut out = Vec::with_capacity(cap.min(frontier.len()));
    for coord in frontier {
        if out.len() >= cap {
            break;
        }
        if visited.insert(coord.clone()) {
            out.push(coord);
        }
    }
    out
}

/// Group `30045:<pubkey>:<d>` coordinates by author with a per-author `d`-tag ceiling
/// (`MAX_DTAGS_PER_AUTHOR`) to bound single-author relay filter fan-out.
pub(crate) fn group_directory_coords_by_author(
    coords: &[String],
) -> HashMap<PublicKey, Vec<String>> {
    let mut by_author: HashMap<PublicKey, Vec<String>> = HashMap::new();
    for coord in coords {
        let parts: Vec<&str> = coord.splitn(3, ':').collect();
        if parts.len() == 3
            && parts[0] == "30045"
            && !parts[2].is_empty()
            && let Ok(pk) = PublicKey::from_hex(parts[1])
        {
            let d_tags = by_author.entry(pk).or_default();
            if d_tags.len() < MAX_DTAGS_PER_AUTHOR && !d_tags.iter().any(|d| d == parts[2]) {
                d_tags.push(parts[2].to_string());
            }
        }
    }
    by_author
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
/// Updates `dir.decryption_failed` explicitly:
/// - `false` when `content` is empty or decryption + JSON parsing succeed (even if `"[]"`)
/// - `true` when `content` is non-empty and decryption or parsing fails (preserving
///   `dir.raw_encrypted_content` verbatim so subsequent saves never destroy private members).
pub async fn try_decrypt_directory_entries(dir: &mut Directory) -> bool {
    let session_gen = auth_store::session_generation();
    let Some(ref ciphertext) = dir.raw_encrypted_content else {
        dir.decryption_failed = false;
        return false;
    };
    if !*nostr_client::HAS_SIGNER.peek() {
        dir.decryption_failed = true;
        return false;
    }
    let Ok(my_pk) = nostr_client::get_cached_pubkey() else {
        dir.decryption_failed = true;
        return false;
    };
    if my_pk.to_hex() != dir.pubkey {
        dir.decryption_failed = true;
        return false;
    }
    let Some(signer) = crate::stores::signer::get_signer() else {
        dir.decryption_failed = true;
        return false;
    };
    let nostr_signer = signer.as_nostr_signer();
    match nostr_signer.nip44_decrypt(&my_pk, ciphertext).await {
        Ok(plaintext) => {
            if !auth_store::session_current(session_gen) {
                dir.entries.retain(|e| !e.is_private());
                dir.decryption_failed = true;
                return false;
            }
            match parse_private_entries_json(&plaintext, &dir.coordinate, &dir.event_id) {
                Ok(private_entries) => {
                    // Replace any previously merged private entries to avoid duplicates.
                    dir.entries.retain(|e| !e.is_private());
                    dir.entries.extend(private_entries);
                    dir.decryption_failed = false;
                    true
                }
                Err(e) => {
                    log::warn!("NKBIP-04 private JSON parse failed for {}: {}", dir.coordinate, e);
                    dir.decryption_failed = true;
                    false
                }
            }
        }
        Err(e) => {
            log::debug!("NKBIP-04 NIP-44 decrypt skipped for {}: {}", dir.coordinate, e);
            dir.decryption_failed = true;
            false
        }
    }
}

async fn fetch_directory_events_with_kb(
    filter: Filter,
    relay_hints: &[String],
) -> StdResult<Vec<NostrEvent>, String> {
    relay::wait_for_user_relays(
        Duration::from_secs(4),
        "directory_store::fetch_directory_events_with_kb",
    )
    .await;
    let client = nostr_client::get_client().ok_or("Client not initialized")?;

    let read_relays = client
        .relays()
        .with_capabilities(nostr_sdk::relay::RelayCapabilities::READ)
        .await;
    let mut urls: Vec<RelayUrl> = read_relays
        .iter()
        .filter(|(_, r)| r.status().is_connected())
        .map(|(u, _)| u.clone())
        .collect();
    if urls.is_empty() {
        urls = read_relays.into_keys().collect();
    }

    let kb_urls = relay::specialty::ensure_knowledge_relays_connected(
        &client,
        relay_hints,
        Duration::from_secs(4),
    )
    .await;
    for u in kb_urls {
        if !urls.contains(&u) {
            urls.push(u);
        }
    }
    for h in relay_hints {
        if let Ok(u) = RelayUrl::parse(h)
            && !urls.contains(&u)
        {
            urls.push(u);
        }
    }
    if urls.is_empty() {
        return Err("No relays available to fetch directories".to_string());
    }

    let targets: Vec<(RelayUrl, Vec<Filter>)> = urls
        .into_iter()
        .map(|url| (url, vec![filter.clone()]))
        .collect();
    let report =
        nostr_client::fetch_events_per_relay_report(&client, targets, Duration::from_secs(8)).await;

    let any_eose = report
        .relays
        .iter()
        .any(|r| matches!(r.outcome, RelayPageOutcome::Eose));
    let mut seen = HashSet::new();
    let mut combined = Vec::new();
    for relay_res in report.relays {
        for ev in relay_res.events {
            if seen.insert(ev.id) {
                combined.push(ev);
            }
        }
    }
    if !any_eose && combined.is_empty() {
        return Err("Directory relay fetch failed (no relay returned EOSE)".to_string());
    }

    if let Ok(db_events) = nostr_client::query_db_with_client(&client, filter).await {
        for ev in db_events {
            if seen.insert(ev.id) {
                combined.push(ev);
            }
        }
    }
    Ok(combined)
}

/// Fetch all kind `30045` directories authored by `pubkey_hex` (deduped by newest per `d` tag).
pub async fn fetch_directories_by_author(pubkey_hex: &str) -> StdResult<Vec<Directory>, String> {
    let generation = auth_store::session_generation();
    let pubkey = PublicKey::from_hex(pubkey_hex).map_err(|e| format!("Invalid pubkey: {e}"))?;

    let filter = Filter::new()
        .kind(Kind::Custom(KIND_DIRECTORY))
        .author(pubkey)
        .limit(100);
    let events = fetch_directory_events_with_kb(filter, &[]).await?;
    if !auth_store::session_current(generation) {
        return Ok(Vec::new());
    }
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
        if !auth_store::session_current(generation) {
            return Ok(Vec::new());
        }
        if let Ok(mut dir) = parse_directory(&ev) {
            try_decrypt_directory_entries(&mut dir).await;
            if !auth_store::session_current(generation) {
                return Ok(Vec::new());
            }
            cache_directory(dir.clone());
            dirs.push(dir);
        }
    }
    dirs.sort_compact_by_key(|d| std::cmp::Reverse(d.created_at));
    Ok(dirs)
}

/// Load the signed-in user's NKBIP-04 `my-book-collection` bookshelf directory (and nested shelves).
pub async fn fetch_user_bookshelf() -> StdResult<Option<Directory>, String> {
    let generation = auth_store::session_generation();
    if !*nostr_client::HAS_SIGNER.peek() {
        return Ok(None);
    }
    let pk = nostr_client::get_cached_pubkey()?;

    let dirs = fetch_directories_by_author(&pk.to_hex()).await?;
    if !auth_store::session_current(generation) {
        return Ok(None);
    }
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
    let session_gen = auth_store::session_generation();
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
        if !auth_store::session_current(session_gen) || map.len() >= MAX_TOTAL_DIRECTORIES {
            break;
        }
        let remaining_budget = MAX_TOTAL_DIRECTORIES.saturating_sub(map.len());
        let next_coords = cap_directory_frontier(frontier, &mut visited, remaining_budget);
        if next_coords.is_empty() {
            break;
        }
        // Serve cached subdirectories first; group remaining uncached coords by author with fan-out caps.
        let mut uncached_coords: Vec<String> = Vec::new();
        let mut next_frontier = Vec::new();
        for coord in next_coords {
            if map.len() >= MAX_TOTAL_DIRECTORIES {
                break;
            }
            if let Some(cached) = get_cached_directory(&coord) {
                for sub in cached.subdirectory_coordinates() {
                    if next_frontier.len() >= MAX_FRONTIER_WIDTH {
                        break;
                    }
                    next_frontier.push(sub.to_string());
                }
                map.insert(cached.coordinate.clone(), cached);
                continue;
            }
            uncached_coords.push(coord);
        }
        let by_author = group_directory_coords_by_author(&uncached_coords);
        for (pk, d_tags) in by_author {
            if !auth_store::session_current(session_gen) || map.len() >= MAX_TOTAL_DIRECTORIES {
                break;
            }
            let filter = Filter::new()
                .kind(Kind::Custom(KIND_DIRECTORY))
                .author(pk)
                .identifiers(d_tags);
            if let Ok(events) = fetch_directory_events_with_kb(filter, &[]).await {
                if !auth_store::session_current(session_gen) {
                    break;
                }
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
                    if !auth_store::session_current(session_gen)
                        || map.len() >= MAX_TOTAL_DIRECTORIES
                    {
                        break;
                    }
                    if let Ok(mut dir) = parse_directory(&ev) {
                        try_decrypt_directory_entries(&mut dir).await;
                        if !auth_store::session_current(session_gen) {
                            break;
                        }
                        for sub in dir.subdirectory_coordinates() {
                            if next_frontier.len() >= MAX_FRONTIER_WIDTH {
                                break;
                            }
                            next_frontier.push(sub.to_string());
                        }
                        cache_directory(dir.clone());
                        map.insert(dir.coordinate.clone(), dir);
                    }
                }
            }
        }
        if !auth_store::session_current(session_gen) {
            break;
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
    let generation = auth_store::session_generation();
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("No signer attached".to_string());
    }
    let my_pk = nostr_client::get_cached_pubkey()?;
    // Preserve pre-existing directory `d` tags verbatim (only normalizing brand-new identifiers
    // when no existing directory is cached under the exact `d_tag`) so updates never orphan/fork
    // an existing non-normalized directory coordinate.
    let raw_trimmed = d_tag.trim();
    let exact_coord = format!("{}:{}:{}", KIND_DIRECTORY, my_pk.to_hex(), raw_trimmed);
    let effective_d = if !raw_trimmed.is_empty()
        && (get_cached_directory(&exact_coord).is_some()
            || BOOKSHELF_DIRECTORY
                .peek()
                .as_ref()
                .is_some_and(|d| d.d_tag == raw_trimmed))
    {
        raw_trimmed.to_string()
    } else {
        let norm_d = crate::utils::nip54::normalize_wiki_dtag(d_tag);
        if norm_d.is_empty() {
            raw_trimmed.to_string()
        } else {
            norm_d
        }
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
    if !auth_store::session_current(generation) {
        return Err("Account session changed while encrypting directory.".to_string());
    }

    let mut tags = build_directory_tags_exact(&effective_d, title, public_entries, Some(&self_coord));
    tags.push(Tag::custom(
        "alt",
        vec![format!(
            "NKBIP-04 directory: {}",
            title.unwrap_or(&effective_d)
        )],
    ));

    let builder = EventBuilder::new(Kind::Custom(KIND_DIRECTORY), content).tags(tags);
    let event = crate::stores::publish_queue::enqueue_builder_for_session(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("directory".to_string()),
        Some(my_pk),
        generation,
        None,
    )
    .await
    .map_err(|e| format!("Failed to publish directory: {e}"))?;

    crate::stores::event_cache::ingest_event(&event);
    let mut parsed = parse_directory(&event)?;
    if !private_entries.is_empty() {
        parsed.entries.extend(private_entries.iter().cloned());
        parsed.decryption_failed = false;
    } else {
        parsed.decryption_failed = preserved_ciphertext.is_some();
    }
    if auth_store::session_current(generation) {
        cache_directory(parsed.clone());
        if parsed.d_tag == DIR_BOOK_COLLECTION {
            *BOOKSHELF_DIRECTORY.write() = Some(parsed.clone());
        }
    }
    Ok(parsed)
}

/// Add or remove a Kind `30040` publication in the signed-in user's NKBIP-04
/// `my-book-collection` bookshelf directory. Returns `Ok(true)` if added, `Ok(false)` if removed.
pub async fn toggle_publication_in_bookshelf(
    publication: &PublicationIndex,
    private: bool,
) -> StdResult<bool, String> {
    if !*nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in to manage your bookshelf".to_string());
    }
    let generation = auth_store::session_generation();
    let _guard = BOOKSHELF_LOCK.lock().await;

    let current = if *DIRECTORY_STORE_INITIALIZED.peek() {
        BOOKSHELF_DIRECTORY.peek().clone()
    } else {
        fetch_user_bookshelf().await?
    };
    if !auth_store::session_current(generation) {
        return Err("Account session changed while updating bookshelf".to_string());
    }

    let mut public_entries: Vec<DirectoryEntry> = Vec::new();
    let mut private_entries: Vec<DirectoryEntry> = Vec::new();
    let mut preserved_ciphertext: Option<String> = None;
    let mut title = Some("My Bookshelf".to_string());
    let mut target_d_tag = DIR_BOOK_COLLECTION.to_string();

    if let Some(dir) = current {
        target_d_tag = dir.d_tag.clone();
        title = dir.title.clone().or(title);
        for e in &dir.entries {
            if e.is_private() {
                private_entries.push(e.clone());
            } else {
                public_entries.push(e.clone());
            }
        }
        // Only preserve ciphertext when decryption explicitly failed — never guess from
        // `private_entries.is_empty()`, which would permanently lock out removing the last
        // decrypted private book.
        if dir.decryption_failed && dir.has_encrypted_content {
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
        &target_d_tag,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_subtree_fanout_caps_frontier_width_total_budget_and_dtags_per_author() {
        let pk = Keys::generate().public_key();
        let pk_hex = pk.to_hex();
        let oversized_frontier: Vec<String> = (0..100)
            .map(|i| format!("{KIND_DIRECTORY}:{pk_hex}:dir-{i}"))
            .collect();

        // 1. Frontier width cap (`MAX_FRONTIER_WIDTH = 32`) applies even when budget is larger.
        let mut visited = HashSet::new();
        let capped = cap_directory_frontier(
            oversized_frontier.clone(),
            &mut visited,
            MAX_TOTAL_DIRECTORIES,
        );
        assert_eq!(capped.len(), MAX_FRONTIER_WIDTH);

        // 2. Remaining total directory budget further clamps frontier width.
        let mut visited_small = HashSet::new();
        let capped_budget = cap_directory_frontier(oversized_frontier.clone(), &mut visited_small, 5);
        assert_eq!(capped_budget.len(), 5);

        // 3. Per-author d-tag grouping deduplicates and enforces `MAX_DTAGS_PER_AUTHOR = 32`.
        let mut dup_coords = oversized_frontier;
        dup_coords.push(format!("{KIND_DIRECTORY}:{pk_hex}:dir-0"));
        dup_coords.push(format!("30040:{pk_hex}:not-a-directory"));
        let grouped = group_directory_coords_by_author(&dup_coords);
        assert_eq!(grouped.len(), 1);
        assert_eq!(grouped.get(&pk).unwrap().len(), MAX_DTAGS_PER_AUTHOR);
    }
}
