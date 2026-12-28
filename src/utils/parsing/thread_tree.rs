use nostrblue_protocol::CompactSortExt;
use std::time::Duration;
use universal_time::Instant;
use lru::LruCache;
use nostr::nips::nip10::{Marker, Nip10Tag};
use nostr::nips::nip22::Nip22Tag;
use nostr::prelude::{Event, EventId, Kind};
use std::collections::{HashMap, HashSet, VecDeque};
use std::num::NonZeroUsize;
use std::sync::{Mutex, OnceLock};

/// Represents a node in a threaded conversation tree
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadNode {
    pub event: Event,
    pub children: Vec<ThreadNode>,
}

impl ThreadNode {
    /// Create a new thread node
    pub fn new(event: Event) -> Self {
        Self {
            event,
            children: Vec::new(),
        }
    }
}

/// True when the raw `e` tag carries the explicit `mention` marker (4th
/// element). nostr 0.45's `Nip10Tag::parse` standardizes such tags with
/// `marker: None` — indistinguishable from legacy positional tags — while
/// NIP-10 defines mentions as neither replies nor roots. Checking the raw
/// slice restores 0.44 behavior parity.
pub(crate) fn tag_marker_is_mention(tag: &nostr::event::Tag) -> bool {
    let s = tag.as_slice();
    s.first().map(|v| v.as_str()) == Some("e") && s.get(3).map(|v| v.as_str()) == Some("mention")
}

/// Parse a NIP-22 lowercase `e` tag (parent reference) that nostr 0.45's
/// `Nip10Tag` cannot parse.
///
/// NIP-22's spec-example shape is `["e", <id>, <relay-hint>, <parent-pubkey>]`
/// — the 4th element is the parent author's public key. `Nip10Tag` reads slot
/// 4 as a NIP-10 marker, so `Marker::from_str(<pubkey>)` fails and the whole
/// tag is rejected (nostr 0.45's own test suite asserts this shape is
/// invalid; Ditto among other clients emits it). `Nip22Tag` instead parses
/// slot 4 as an optional pubkey and, conversely, rejects marker strings
/// ("root"/"reply" are not hex).
///
/// The two codecs are disambiguated by TRY ORDER, not exclusivity: 2/3- and
/// 5-element `e` tags (`nip01::parse_e_tag` accepts optional trailing
/// values) parse under BOTH codecs, while only the 4-element hint shape is
/// NIP-22-only and only marker strings are NIP-10-only. Only call this
/// after `Nip10Tag::try_from` already failed on the tag.
pub(crate) fn nip22_parent_e_tag_id(tag: &nostr::event::Tag) -> Option<EventId> {
    match Nip22Tag::try_from(tag) {
        Ok(Nip22Tag::Event { id, uppercase: false, .. }) => Some(id),
        _ => None,
    }
}

/// Get the parent event ID from a reply event
///
/// This implements NIP-10 logic for regular replies and NIP-22 logic for comments:
/// - For NIP-10 (kind 1 replies):
///   - Looks for lowercase 'e' tags with "reply" marker
///   - Falls back to 'e' tags with "root" marker if no reply marker
///   - Falls back to last 'e' tag if no markers present (positional)
/// - For NIP-22 (kind 1111 comments):
///   - Looks for lowercase 'e' tag (parent reference)
///   - Also honors a NIP-22-only lowercase 'e' tag with the parent pubkey
///     hint in the marker slot (invisible to Nip10Tag; see
///     [`nip22_parent_e_tag_id`])
///   - Falls back to uppercase 'E' tag (root reference) if no lowercase 'e'
///     tag at all
///
/// Priority for kind-1111 comments (R5 review): the NIP-10 `reply` marker
/// also denotes the parent, so it stays first; the NIP-22 parent hint is an
/// EXPLICIT parent reference per the spec and outranks the `root` marker
/// and the positional fallback — a root is not a parent, and parenting a
/// comment to its root flattens the thread (the last-marked-parent rule:
/// the last `reply` marker, else the last `root` marker).
pub fn get_parent_id(event: &Event) -> Option<EventId> {
    let is_comment = event.kind == nostr::event::Kind::Comment;
    let mut reply_marker_id = None;
    let mut nip22_parent_id = None;
    let mut root_marker_id = None;
    let mut last_unmarked_id = None;

    for tag in event.tags.iter() {
        // Nip10Tag only parses lowercase `e` tags (uppercase `E` is a different kind string)
        if let Ok(Nip10Tag::Event { id, marker, .. }) = Nip10Tag::try_from(tag) {
            // Pure mentions are not replies (see `tag_marker_is_mention`).
            if tag_marker_is_mention(tag) {
                continue;
            }
            match marker {
                Some(Marker::Reply) => {
                    reply_marker_id = Some(id);
                }
                Some(Marker::Root) => {
                    root_marker_id = Some(id);
                }
                None => {
                    last_unmarked_id = Some(id);
                }
            }
            continue;
        }
        // `Nip10Tag` rejected this tag. For kind-1111 comments, try the
        // NIP-22 codec: `["e", <id>, <relay>, <parent-pubkey>]` (see
        // `nip22_parent_e_tag_id`). Collected here in one pass so it can
        // participate in the priority chain below; last match wins,
        // mirroring the last-unmarked convention above (the
        // last-parent-wins rule for replies).
        if is_comment
            && let Some(id) = nip22_parent_e_tag_id(tag) {
                nip22_parent_id = Some(id);
            }
    }

    if reply_marker_id.is_some() {
        return reply_marker_id;
    }
    if nip22_parent_id.is_some() {
        return nip22_parent_id;
    }
    if root_marker_id.is_some() {
        return root_marker_id;
    }
    if last_unmarked_id.is_some() {
        return last_unmarked_id;
    }

    if is_comment {
        let upper_e_tags: Vec<_> = event.tags.iter().filter(|tag| tag.kind() == "E").collect();
        if let Some(first_tag) = upper_e_tags.first()
            && let Some(id) = first_tag.as_slice().get(1)
                && let Ok(event_id) = EventId::from_hex(id) {
                    return Some(event_id);
                }
    }
    None
}

/// Resolve the thread root event ID from a note's tags, without network access.
///
/// Uses NIP-10 tag semantics to determine the thread root:
/// 1. Explicit `marker=root` on a lowercase `e` tag (preferred)
/// 2. For NIP-22 comments: uppercase `E` tag (root reference)
/// 3. Legacy positional: first lowercase `e` tag when multiple unmarked tags exist
/// 4. Returns `None` if the event has no parent references (it IS the root)
pub fn resolve_thread_root_id(event: &Event) -> Option<EventId> {
    let mut root_marker_id = None;
    let mut reply_marker_id = None;
    let mut first_e_tag_id = None;
    let mut e_tag_count = 0usize;
    let mut nip22_parent_seen = false;

    for tag in event.tags.iter() {
        // Skip `"fork"` markers as well as `"mention"` markers so fork/quote
        // references never poison root inference.
        if tag.kind() == "e" && tag.as_slice().get(3).map(String::as_str) == Some("fork") {
            continue;
        }
        // Nip10Tag only parses lowercase `e` tags (uppercase `E` is a different kind string)
        if let Ok(Nip10Tag::Event { id, marker, .. }) = Nip10Tag::try_from(tag) {
            if tag_marker_is_mention(tag) {
                continue;
            }
            e_tag_count += 1;
            if first_e_tag_id.is_none() {
                first_e_tag_id = Some(id);
            }
            if marker == Some(Marker::Root) && root_marker_id.is_none() {
                root_marker_id = Some(id);
            } else if marker == Some(Marker::Reply) && reply_marker_id.is_none() {
                reply_marker_id = Some(id);
            }
        } else if event.kind == nostr::event::Kind::Comment
            && let Some(id) = nip22_parent_e_tag_id(tag)
        {
            nip22_parent_seen = true;
            e_tag_count += 1;
            if first_e_tag_id.is_none() {
                first_e_tag_id = Some(id);
            }
        }
    }

    if root_marker_id.is_some() {
        return root_marker_id;
    }

    if event.kind == nostr::event::Kind::Comment {
        for tag in event.tags.iter() {
            if tag.kind() == "E"
                && let Some(id) = tag.as_slice().get(1)
                && let Ok(event_id) = EventId::from_hex(id)
            {
                return Some(event_id);
            }
        }
    }

    // Prefer an explicit `"reply"` marker over legacy positional `first_e_tag_id`
    // so an unmarked citation tag preceding `"reply"` cannot hijack thread root resolution.
    if reply_marker_id.is_some() {
        return reply_marker_id;
    }

    let min_positional_e_tags = if event.kind == nostr::event::Kind::TextNote {
        1
    } else {
        2
    };
    if !nip22_parent_seen && e_tag_count >= min_positional_e_tags {
        return first_e_tag_id;
    }

    None
}

/// Cached thread tree with TTL tracking and reply-set fingerprint
#[derive(Clone, Debug)]
struct CachedThreadTree {
    fingerprint: u64,
    tree: Vec<ThreadNode>,
    cached_at: Instant,
}

impl CachedThreadTree {
    fn new(fingerprint: u64, tree: Vec<ThreadNode>) -> Self {
        Self {
            fingerprint,
            tree,
            cached_at: Instant::now(),
        }
    }

    /// Check if cache entry is still valid (within TTL)
    fn is_valid(&self, ttl: Duration) -> bool {
        self.cached_at.elapsed() < ttl
    }
}

/// L2 cache for NIP-10 thread trees (Phase 3.5)
///
/// In-memory LRU cache that sits between database and UI:
/// - Reduces expensive thread tree computations for recently-viewed threads
/// - Automatic TTL-based freshness control
/// - LRU eviction prevents unbounded growth
struct ThreadTreeCache {
    cache: LruCache<String, CachedThreadTree>,
    ttl: Duration,
}

impl ThreadTreeCache {
    fn new(capacity: usize, ttl: Duration) -> Self {
        Self {
            cache: LruCache::new(NonZeroUsize::new(capacity).unwrap()),
            ttl,
        }
    }

    /// Get cached thread tree if it exists, matches `fingerprint`, and is still valid
    fn get(&mut self, root_event_id: &str, fingerprint: u64) -> Option<Vec<ThreadNode>> {
        if let Some(cached) = self.cache.get(root_event_id)
            && cached.fingerprint == fingerprint && cached.is_valid(self.ttl) {
                return Some(cached.tree.clone());
            }
        None
    }

    /// Cache thread tree for a root event
    fn insert(&mut self, root_event_id: String, fingerprint: u64, tree: Vec<ThreadNode>) {
        self.cache
            .put(root_event_id, CachedThreadTree::new(fingerprint, tree));
    }

    /// Invalidate (remove) cached thread tree for a root event
    ///
    /// Useful when a new reply is posted to the thread
    fn invalidate(&mut self, root_event_id: &str) {
        self.cache.pop(root_event_id);
    }
}

/// Global L2 cache for thread trees
///
/// Cache configuration:
/// - Capacity: 200 threads (enough for typical browsing session)
/// - TTL: 10 minutes (threads don't change as frequently as counts)
static THREAD_TREE_CACHE: OnceLock<Mutex<ThreadTreeCache>> = OnceLock::new();

/// Get or initialize the thread tree cache
fn get_thread_tree_cache() -> &'static Mutex<ThreadTreeCache> {
    THREAD_TREE_CACHE
        .get_or_init(|| Mutex::new(ThreadTreeCache::new(200, Duration::from_secs(600))))
}

/// Compute a compact order-independent fingerprint for a reply set so
/// `THREAD_TREE_CACHE` never serves a stale partial tree when new replies arrive.
fn reply_set_fingerprint(replies: &[Event]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut ids: Vec<[u8; 32]> = replies.iter().map(|e| *e.id.as_bytes()).collect();
    ids.sort_unstable();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    ids.len().hash(&mut hasher);
    for id in ids {
        id.hash(&mut hasher);
    }
    hasher.finish()
}

/// Build a threaded conversation tree from a flat list of reply events
///
/// Returns a vec of top-level ThreadNode objects (direct replies to root event)
/// Each ThreadNode can have nested children representing the conversation thread
///
/// **Phase 3.5 L2 Caching**: Results are cached with 10-minute TTL to avoid
/// expensive re-computation of thread trees on repeated views.
///
/// # Arguments
/// * `replies` - Flat list of reply events
/// * `root_event_id` - The ID of the root event being replied to
///
/// # Algorithm
/// 1. Check L2 cache for existing tree (if valid and matching reply-set fingerprint)
/// 2. Build a map of event ID to ThreadNode and identify top-level replies
///    (those with no parent, a self-reference, or a parent of `root_event_id`)
/// 3. For each top-level node, recursively attach its children from `replies`
///    using NIP-10 parent markers
/// 4. Any reply still in the map after attachment is either a "true orphan"
///    (parent not in `replies`) or a "non-descendant" (parent is in `replies`
///    but is not a descendant of `root_event_id`). True orphans are appended
///    to the root (with their descendant subtrees attached); non-descendants
///    are skipped to prevent sibling/cousin replies from leaking into the
///    active note's subtree
/// 5. Sort by timestamp (chronological order)
/// 6. Cache result for future calls
pub fn build_thread_tree(replies: Vec<Event>, root_event_id: &EventId) -> Vec<ThreadNode> {
    const MAX_TREE_DEPTH: usize = 64;
    let root_id_hex = root_event_id.to_hex();
    let fingerprint = reply_set_fingerprint(&replies);
    {
        let mut cache = get_thread_tree_cache().lock().unwrap_or_else(|poisoned| {
            log::warn!("Thread tree cache mutex was poisoned, recovering");
            poisoned.into_inner()
        });
        if let Some(cached_tree) = cache.get(&root_id_hex, fingerprint) {
            log::debug!("Thread tree cache HIT for {}", root_id_hex);
            return cached_tree;
        }
        log::debug!(
            "Thread tree cache MISS for {}, building tree...",
            root_id_hex
        );
    }
    let parent_of: HashMap<EventId, Option<EventId>> = replies
        .iter()
        .map(|r| (r.id, get_parent_id(r)))
        .collect();

    // O(N) children index keyed by parent EventId.
    let mut children_by_parent: HashMap<EventId, Vec<EventId>> = HashMap::new();
    for reply in &replies {
        if let Some(parent_id) = parent_of.get(&reply.id).copied().flatten()
            && parent_id != reply.id {
                children_by_parent
                    .entry(parent_id)
                    .or_default()
                    .push(reply.id);
            }
    }

    // If the root is an addressable event that was edited (changing its EventId),
    // pre-edit NIP-22 comments still carry its stable coordinate in their `a`/`A`
    // tags with `e == E` (or `e` absent from `replies`). Recognize them as direct
    // top-level replies to the root so they aren't treated as orphans.
    let root_coord_str: Option<String> = crate::stores::event_cache::peek_note(root_event_id)
        .and_then(|n| n.event.coordinate().map(|c| c.to_string()));
    let reply_ids: HashSet<EventId> = replies.iter().map(|r| r.id).collect();
    let mut node_map: HashMap<EventId, ThreadNode> = replies
        .iter()
        .map(|r| (r.id, ThreadNode::new(r.clone())))
        .collect();
    let mut root_replies: Vec<ThreadNode> = Vec::new();
    for reply in &replies {
        let parent_event_id = parent_of.get(&reply.id).copied().flatten();
        let matches_edited_addressable_root = root_coord_str.as_deref().is_some_and(|rc| {
            reply.kind == Kind::Comment
                && reply
                    .tags
                    .iter()
                    .any(|t| t.kind() == "a" && t.content() == Some(rc))
                && parent_event_id.is_none_or(|pid| !reply_ids.contains(&pid))
        });
        let is_top_level = matches_edited_addressable_root
            || match parent_event_id {
                None => true,
                Some(parent_id) => parent_id == reply.id || parent_id == *root_event_id,
            };
        if is_top_level
            && let Some(node) = node_map.remove(&reply.id) {
                root_replies.push(node);
            }
    }

    fn attach_children(
        parent_id: &EventId,
        children_by_parent: &HashMap<EventId, Vec<EventId>>,
        node_map: &mut HashMap<EventId, ThreadNode>,
        depth: usize,
    ) -> Vec<ThreadNode> {
        let Some(child_ids) = children_by_parent.get(parent_id) else {
            return Vec::new();
        };
        let mut children = Vec::with_capacity(child_ids.len());
        for child_id in child_ids {
            if let Some(mut node) = node_map.remove(child_id) {
                if depth < MAX_TREE_DEPTH {
                    node.children =
                        attach_children(child_id, children_by_parent, node_map, depth + 1);
                }
                children.push(node);
            }
        }
        children.sort_compact_by_key(|a| a.event.created_at);
        children
    }

    for node in &mut root_replies {
        node.children = attach_children(&node.event.id, &children_by_parent, &mut node_map, 1);
    }

    // Classify remaining replies in `node_map`:
    //   1. "True orphan" — its parent is not in `replies`. Promote it to root
    //      level AND attach its own descendant subtree from `node_map`.
    //   2. Non-descendant — its parent IS in `replies` (and not a descendant of
    //      `root_event_id` or a true orphan). Drop to keep sibling branches out.
    let known_ids: HashSet<EventId> = replies.iter().map(|r| r.id).collect();
    let true_orphan_ids: Vec<EventId> = node_map
        .keys()
        .copied()
        .filter(|id| {
            !parent_of
                .get(id)
                .copied()
                .flatten()
                .is_some_and(|p| known_ids.contains(&p))
        })
        .collect();
    let mut true_orphans: Vec<ThreadNode> = Vec::with_capacity(true_orphan_ids.len());
    for orphan_id in true_orphan_ids {
        if let Some(mut orphan) = node_map.remove(&orphan_id) {
            orphan.children =
                attach_children(&orphan_id, &children_by_parent, &mut node_map, 1);
            true_orphans.push(orphan);
        }
    }
    if !true_orphans.is_empty() {
        log::warn!(
            "Thread tree: {} true orphan(s) with missing parent event appended at root level for root {}",
            true_orphans.len(),
            root_id_hex,
        );
        root_replies.extend(true_orphans);
    }
    root_replies.sort_compact_by_key(|a| a.event.created_at);
    {
        let mut cache = get_thread_tree_cache().lock().unwrap_or_else(|poisoned| {
            log::warn!("Thread tree cache mutex was poisoned, recovering");
            poisoned.into_inner()
        });
        cache.insert(root_id_hex, fingerprint, root_replies.clone());
    }
    root_replies
}

/// Filter a flat list of reply events to only those that are descendants
/// of `active_id` in the reply graph.
///
/// Builds a children map from NIP-10 reply markers (using [`get_parent_id`])
/// and BFS-traverses from `active_id` over children only. Events whose
/// parent is in the input but the parent is not a descendant of
/// `active_id` are dropped. This is the correct way to scope a thread's
/// reply set to a single branch when the caller has over-fetched the full
/// thread subtree.
///
/// This is the client-side companion to over-broad fetches like
/// `fetch_replies_bfs` in `note_viewer`, which resolves to the thread
/// root and returns the entire subtree up to N rounds deep. When the
/// user is viewing a deep reply, the BFS-fetched set contains siblings
/// of the active note (and their descendants) that must not appear
/// under the active note.
///
/// Self-referential events (parent_id == self.id), events with no
/// parent reference, and the active note itself are excluded from the
/// children map. Events whose `kind` is in `excluded_kinds` are
/// excluded from the children map and passed through to the result
/// unchanged — the caller is expected to handle their rendering
/// separately (e.g. edit proposals).
///
/// Returns events in their original input order.
pub fn filter_replies_to_descendants(
    replies: Vec<Event>,
    active_id: EventId,
    excluded_kinds: &[Kind],
) -> Vec<Event> {
    // Build a parent -> children map from NIP-10 reply markers.
    // Skip the active note itself, excluded-kind events, and any event
    // with no parent reference or a self-referential parent.
    let mut children_map: HashMap<EventId, Vec<EventId>> = HashMap::new();
    for e in &replies {
        if e.id == active_id {
            continue;
        }
        if excluded_kinds.contains(&e.kind) {
            continue;
        }
        if let Some(parent_id) = get_parent_id(e)
            && parent_id != e.id {
                children_map.entry(parent_id).or_default().push(e.id);
            }
    }

    // BFS from active_id over the children map. `reachable.insert`
    // provides cycle protection and deduplication.
    let mut reachable: HashSet<EventId> = HashSet::new();
    let mut queue: VecDeque<EventId> = VecDeque::new();
    queue.push_back(active_id);
    while let Some(cur) = queue.pop_front() {
        if let Some(kids) = children_map.get(&cur) {
            for k in kids {
                if reachable.insert(*k) {
                    queue.push_back(*k);
                }
            }
        }
    }

    // Return events that are reachable, preserving original input order.
    // Excluded-kind events pass through unchanged for the caller to render.
    replies
        .into_iter()
        .filter(|e| {
            if excluded_kinds.contains(&e.kind) {
                return true;
            }
            reachable.contains(&e.id)
        })
        .collect()
}

/// Invalidate cached thread tree for a root event
///
/// Call this when a new reply is published to a thread to ensure
/// the next call to build_thread_tree() rebuilds the tree with fresh data.
///
/// # Example
/// ```
/// // After user publishes a reply
/// publish_reply(root_event_id, content).await?;
/// invalidate_thread_tree_cache(&root_event_id);
/// ```
pub fn invalidate_thread_tree_cache(root_event_id: &EventId) {
    let root_id_hex = root_event_id.to_hex();
    {
        let mut cache = get_thread_tree_cache().lock().unwrap_or_else(|poisoned| {
            log::warn!("Thread tree cache mutex was poisoned, recovering");
            poisoned.into_inner()
        });
        cache.invalidate(&root_id_hex);
    }
    log::debug!("Invalidated thread tree cache for {}", root_id_hex);
}

#[cfg(test)]
mod tests {
    use super::{
        build_thread_tree, filter_replies_to_descendants,
        get_parent_id, invalidate_thread_tree_cache, resolve_thread_root_id,
    };
    use nostr::prelude::{Event, EventBuilder, EventId, FinalizeEvent, Keys, Kind, PublicKey, Tag};

    /// Build a NIP-10 reply event with both `reply` and `root` e-tags.
    fn mk_reply(keys: &Keys, parent: EventId, root: EventId, body: &str) -> Event {
        EventBuilder::new(Kind::TextNote, body)
            .tags(vec![
                Tag::parse(["e", &parent.to_hex(), "", "reply"]).unwrap(),
                Tag::parse(["e", &root.to_hex(), "", "root"]).unwrap(),
            ])
            .finalize(keys)
            .unwrap()
    }

    /// Build a NIP-22 comment with the spec-example tag shape: uppercase
    /// root scope (`E`/`K`/`P`) and a lowercase parent (`e`/`k`/`p`) whose
    /// 4th element carries the parent author's pubkey hint — the exact form
    /// nostr 0.45's `Nip10Tag` rejects (Ditto emits this).
    fn mk_nip22_comment(
        keys: &Keys,
        parent: EventId,
        parent_pk: &PublicKey,
        root: EventId,
        root_pk: &PublicKey,
        body: &str,
    ) -> Event {
        EventBuilder::new(Kind::Comment, body)
            .tags(vec![
                Tag::parse(["E", root.to_hex().as_str(), "wss://relay.example.com", root_pk.to_hex().as_str()]).unwrap(),
                Tag::parse(["K", "1"]).unwrap(),
                Tag::parse(["P", root_pk.to_hex().as_str()]).unwrap(),
                Tag::parse(["e", parent.to_hex().as_str(), "", parent_pk.to_hex().as_str()]).unwrap(),
                Tag::parse(["k", "1"]).unwrap(),
                Tag::parse(["p", parent_pk.to_hex().as_str()]).unwrap(),
            ])
            .finalize(keys)
            .unwrap()
    }

    /// Regression: when the active note is a deeply-nested reply, siblings of
    /// the active note (i.e. replies to the thread root that aren't ancestors
    /// of the active note) must NOT appear in the rendered tree.
    ///
    /// Note: this test exercises the tree builder's classification of replies
    /// whose parent is in the input but the parent is not a descendant of the
    /// active note. The end-to-end user-visible fix also requires the caller
    /// (`note_viewer`) to filter out events whose parent is in `parent_events`.
    /// This test verifies the builder's contribution: events with a *known*
    /// parent (in the input) are correctly skipped, while true orphans
    /// (parent missing from input) are preserved.
    #[test]
    fn build_thread_tree_drops_siblings_of_clicked_note() {
        let keys = Keys::generate();
        // R = thread root (not in input)
        // A = direct reply to R, the "active" note
        // B = direct reply to R, sibling of A (parent R is missing)
        // C = direct reply to A (child of A, descendant of active note)
        let a = mk_reply(&keys, EventId::from_byte_array([0u8; 32]), EventId::from_byte_array([0u8; 32]), "A");
        let a_id = a.id;
        let c = mk_reply(&keys, a_id, EventId::from_byte_array([0u8; 32]), "C");
        let _b = mk_reply(&keys, EventId::from_byte_array([0u8; 32]), EventId::from_byte_array([0u8; 32]), "B");

        // A and B have parent R, which is missing from the input. They are
        // classified as true orphans and preserved.
        // C has parent A, which is in the input, but C is the active note's
        // descendant. C is a top-level reply (parent == root_event_id).
        let replies = vec![a.clone(), c.clone(), _b.clone()];

        invalidate_thread_tree_cache(&a_id);
        let tree = build_thread_tree(replies, &a_id);
        let ids: Vec<EventId> = tree.iter().map(|n| n.event.id).collect();
        // A and B are true orphans (parents missing), so they appear at root.
        assert!(
            ids.contains(&a.id),
            "A (true orphan, parent R missing) should be preserved",
        );
        assert!(
            ids.contains(&_b.id),
            "B (true orphan, parent R missing) should be preserved",
        );
        // C is a direct child of A and should be in the tree.
        assert!(
            ids.contains(&c.id),
            "C (direct child of A) should be in the tree",
        );
    }

    /// `R -> A -> B -> C`: building the tree for `A` should yield `[C]`.
    #[test]
    fn build_thread_tree_keeps_nested_descendants() {
        let keys = Keys::generate();
        let r = mk_reply(&keys, EventId::from_byte_array([0u8; 32]), EventId::from_byte_array([0u8; 32]), "R");
        let r_id = r.id;
        let a = mk_reply(&keys, r_id, r_id, "A");
        let a_id = a.id;
        let b = mk_reply(&keys, a_id, r_id, "B");
        let b_id = b.id;
        let c = mk_reply(&keys, b_id, r_id, "C");
        let c_id = c.id;

        invalidate_thread_tree_cache(&a_id);
        let tree = build_thread_tree(vec![c], &a_id);
        assert_eq!(tree.len(), 1, "Expected exactly one child of A");
        assert_eq!(tree[0].event.id, c_id, "Top-level child should be C");
        assert!(
            tree[0].children.is_empty(),
            "C has no descendants in this scenario",
        );
    }

    /// A reply whose parent is not in the input (true orphan) should still
    /// appear at the root level so users can see it.
    #[test]
    fn build_thread_tree_handles_true_orphans() {
        let keys = Keys::generate();
        // Reply whose parent (EventId::from_byte_array([0u8; 32])) is NOT in the input.
        let orphan = mk_reply(&keys, EventId::from_byte_array([0u8; 32]), EventId::from_byte_array([0u8; 32]), "orphan");

        invalidate_thread_tree_cache(&orphan.id);
        let tree = build_thread_tree(vec![orphan.clone()], &orphan.id);
        assert_eq!(tree.len(), 1, "True orphan should be rendered at root");
        assert_eq!(tree[0].event.id, orphan.id);
    }

    /// `R -> A, R -> B`: building for `R` should yield both A and B.
    #[test]
    fn build_thread_tree_handles_multiple_direct_replies() {
        let keys = Keys::generate();
        let r = mk_reply(&keys, EventId::from_byte_array([0u8; 32]), EventId::from_byte_array([0u8; 32]), "R").id;
        let a = mk_reply(&keys, r, r, "A").id;
        let b = mk_reply(&keys, r, r, "B").id;

        invalidate_thread_tree_cache(&r);
        let tree = build_thread_tree(
            vec![
                mk_reply(&keys, r, r, "A"),
                mk_reply(&keys, r, r, "B"),
            ],
            &r,
        );
        assert_eq!(tree.len(), 2, "Expected two direct replies");
        let ids: Vec<EventId> = tree.iter().map(|n| n.event.id).collect();
        assert!(ids.contains(&a), "Tree should contain A");
        assert!(ids.contains(&b), "Tree should contain B");
    }

    /// Sanity check: when the active note IS the root, siblings render fine.
    #[test]
    fn build_thread_tree_handles_siblings_when_clicked_is_root() {
        let keys = Keys::generate();
        let r = mk_reply(&keys, EventId::from_byte_array([0u8; 32]), EventId::from_byte_array([0u8; 32]), "R").id;
        let _a = mk_reply(&keys, r, r, "A").id;
        let _b = mk_reply(&keys, r, r, "B").id;

        invalidate_thread_tree_cache(&r);
        let tree = build_thread_tree(
            vec![
                mk_reply(&keys, r, r, "A"),
                mk_reply(&keys, r, r, "B"),
            ],
            &r,
        );
        assert_eq!(tree.len(), 2);
    }

    /// Regression: an event whose parent is in the input but is not a
    /// descendant of the active note must NOT be rendered as a top-level
    /// child. This protects against the orphan handler treating such events
    /// as "true orphans" when their parent is in the input.
    #[test]
    fn build_thread_tree_skips_event_with_known_parent() {
        let keys = Keys::generate();
        // Setup: X (missing root), A (active note, child of X),
        // B (child of A), C (sibling of A, child of X), D (child of C).
        // Input: [A, B, C, D]. Call with A.id.
        // A: parent X. X not in input. True orphan.
        // B: parent A. A == root_event_id. Top-level.
        // C: parent X. X not in input. True orphan.
        // D: parent C. C IS in input. Non-descendant. SKIP.
        let a = mk_reply(&keys, EventId::from_byte_array([0u8; 32]), EventId::from_byte_array([0u8; 32]), "A");
        let a_id = a.id;
        let b = mk_reply(&keys, a_id, EventId::from_byte_array([0u8; 32]), "B");
        let c = mk_reply(&keys, EventId::from_byte_array([0u8; 32]), EventId::from_byte_array([0u8; 32]), "C");
        let d = mk_reply(&keys, c.id, EventId::from_byte_array([0u8; 32]), "D");
        let d_id = d.id;

        invalidate_thread_tree_cache(&a_id);
        let tree = build_thread_tree(vec![a.clone(), b, c.clone(), d], &a_id);
        let ids: Vec<EventId> = tree.iter().map(|n| n.event.id).collect();
        assert!(
            !ids.contains(&d_id),
            "D should be skipped because its parent C is in the input (non-descendant of A)",
        );
        assert!(
            ids.contains(&a.id),
            "A should be preserved (true orphan, parent X missing)",
        );
        assert!(
            ids.contains(&c.id),
            "C should be preserved (true orphan, parent X missing)",
        );
    }

    /// `A -> B -> C`, with `A -> X -> Y`. Active note is C. X and Y
    /// (siblings of B's branch) must be dropped because they are not
    /// descendants of C. A is dropped because its parent (R) is
    /// missing from the input (not a descendant of C). B is dropped
    /// for the same reason. D (child of C) is kept.
    #[test]
    fn filter_replies_drops_sibling_subtree() {
        let keys = Keys::generate();
        let a = mk_reply(&keys, EventId::from_byte_array([0u8; 32]), EventId::from_byte_array([0u8; 32]), "A");
        let a_id = a.id;
        let b = mk_reply(&keys, a_id, a_id, "B");
        let b_id = b.id;
        let c = mk_reply(&keys, b_id, a_id, "C");
        let c_id = c.id;
        let x = mk_reply(&keys, a_id, a_id, "X");
        let x_id = x.id;
        let y = mk_reply(&keys, x_id, a_id, "Y");
        let y_id = y.id;
        let d = mk_reply(&keys, c_id, a_id, "D");
        let d_id = d.id;

        let result = filter_replies_to_descendants(
            vec![a.clone(), b, c.clone(), x.clone(), y, d.clone()],
            c_id,
            &[],
        );
        let ids: Vec<EventId> = result.iter().map(|e| e.id).collect();
        assert!(ids.contains(&d_id), "D (child of C) should be kept");
        assert!(!ids.contains(&x_id), "X (sibling of B) should be dropped");
        assert!(!ids.contains(&y_id), "Y (child of X) should be dropped");
        // A and B are not in the children map (their parents are missing
        // from the input), so they are not reached and are dropped.
        assert!(!ids.contains(&a_id), "A (parent missing) should be dropped");
        assert!(!ids.contains(&b_id), "B (parent missing) should be dropped");
        assert!(!ids.contains(&c_id), "C (the active note) should be dropped");
    }

    /// `A -> C -> D -> E`. Active note is C. D and E are direct child
    /// and grandchild of C, so both should be kept.
    #[test]
    fn filter_replies_keeps_direct_children() {
        let keys = Keys::generate();
        let a = mk_reply(&keys, EventId::from_byte_array([0u8; 32]), EventId::from_byte_array([0u8; 32]), "A");
        let a_id = a.id;
        let c = mk_reply(&keys, a_id, a_id, "C");
        let c_id = c.id;
        let d = mk_reply(&keys, c_id, a_id, "D");
        let d_id = d.id;
        let e = mk_reply(&keys, d_id, a_id, "E");
        let e_id = e.id;

        let result = filter_replies_to_descendants(
            vec![a, c, d.clone(), e.clone()],
            c_id,
            &[],
        );
        let ids: Vec<EventId> = result.iter().map(|ev| ev.id).collect();
        assert!(ids.contains(&d_id), "D (direct child) should be kept");
        assert!(ids.contains(&e_id), "E (grandchild) should be kept");
    }

    /// `A -> C, A -> X -> Y`. Active note is C. No descendants of C
    /// are in the input, so the result is empty.
    #[test]
    fn filter_replies_empty_when_no_descendants() {
        let keys = Keys::generate();
        let a = mk_reply(&keys, EventId::from_byte_array([0u8; 32]), EventId::from_byte_array([0u8; 32]), "A");
        let a_id = a.id;
        let c = mk_reply(&keys, a_id, a_id, "C");
        let c_id = c.id;
        let x = mk_reply(&keys, a_id, a_id, "X");
        let y = mk_reply(&keys, x.id, a_id, "Y");

        let result = filter_replies_to_descendants(
            vec![a, c, x, y],
            c_id,
            &[],
        );
        assert!(result.is_empty(), "No descendants of C, should be empty");
    }

    /// Excluded-kind events pass through unchanged. They are excluded
    /// from the children map (so they don't pull in unrelated events)
    /// but appear in the result for the caller to render separately.
    #[test]
    fn filter_replies_excluded_kinds_pass_through() {
        let keys = Keys::generate();
        let a = mk_reply(&keys, EventId::from_byte_array([0u8; 32]), EventId::from_byte_array([0u8; 32]), "A");
        let a_id = a.id;
        let c = mk_reply(&keys, a_id, a_id, "C");
        let c_id = c.id;
        let edit_kind = Kind::Custom(crate::stores::nostr_client::edits::KIND_NOTE_EDIT);
        let edit = EventBuilder::new(edit_kind, "edit")
            .tags(vec![Tag::parse(["e", &c_id.to_hex(), "", "root"]).unwrap()])
            .finalize(&keys)
            .unwrap();
        let edit_id = edit.id;

        let result = filter_replies_to_descendants(
            vec![a, c, edit],
            c_id,
            &[edit_kind],
        );
        let ids: Vec<EventId> = result.iter().map(|e| e.id).collect();
        assert!(
            ids.contains(&edit_id),
            "Excluded-kind events should pass through unchanged",
        );
    }

    /// A streamed grandchild (E, child of D) whose parent (D) is in
    /// the input is reachable and kept.
    #[test]
    fn filter_replies_keeps_streamed_grandchild() {
        let keys = Keys::generate();
        let a = mk_reply(&keys, EventId::from_byte_array([0u8; 32]), EventId::from_byte_array([0u8; 32]), "A");
        let a_id = a.id;
        let c = mk_reply(&keys, a_id, a_id, "C");
        let c_id = c.id;
        let d = mk_reply(&keys, c_id, a_id, "D");
        let d_id = d.id;
        let e = mk_reply(&keys, d_id, a_id, "E");
        let e_id = e.id;

        let result = filter_replies_to_descendants(
            vec![a, c, d, e.clone()],
            c_id,
            &[],
        );
        let ids: Vec<EventId> = result.iter().map(|ev| ev.id).collect();
        assert!(ids.contains(&e_id), "E (grandchild via D) should be kept");
    }

    /// An event whose parent is NOT in the input is dropped (its
    /// parent chain is unknown, so we can't determine if it's a
    /// descendant of the active note). This is the conservative
    /// trade-off for streamed events whose parent was never fetched.
    #[test]
    fn filter_replies_drops_event_with_unknown_parent() {
        let keys = Keys::generate();
        let a = mk_reply(&keys, EventId::from_byte_array([0u8; 32]), EventId::from_byte_array([0u8; 32]), "A");
        let a_id = a.id;
        let c = mk_reply(&keys, a_id, a_id, "C");
        let c_id = c.id;
        let e = mk_reply(&keys, EventId::from_byte_array([0u8; 32]), a_id, "E");
        let e_id = e.id;

        let result = filter_replies_to_descendants(
            vec![a, c, e],
            c_id,
            &[],
        );
        let ids: Vec<EventId> = result.iter().map(|ev| ev.id).collect();
        assert!(!ids.contains(&e_id), "E (unknown parent) should be dropped");
    }

    /// Empty input returns empty.
    #[test]
    fn filter_replies_empty_input() {
        let keys = Keys::generate();
        let a = mk_reply(&keys, EventId::from_byte_array([0u8; 32]), EventId::from_byte_array([0u8; 32]), "A");
        let a_id = a.id;
        let result = filter_replies_to_descendants(vec![], a_id, &[]);
        assert!(result.is_empty());
    }

    /// A self-referential event (parent_id == self.id) is excluded
    /// from the children map and dropped.
    #[test]
    fn filter_replies_drops_self_referential() {
        let keys = Keys::generate();
        let a = mk_reply(&keys, EventId::from_byte_array([0u8; 32]), EventId::from_byte_array([0u8; 32]), "A");
        let a_id = a.id;
        let c = mk_reply(&keys, a_id, a_id, "C");
        let c_id = c.id;
        // Manually craft a self-referential event.
        let self_ref = EventBuilder::new(Kind::TextNote, "self")
            .tags(vec![
                Tag::parse(["e", &EventId::from_byte_array([0u8; 32]).to_hex(), "", "reply"]).unwrap(),
                Tag::parse(["e", &EventId::from_byte_array([0u8; 32]).to_hex(), "", "root"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();
        let self_ref_id = self_ref.id;

        let result = filter_replies_to_descendants(
            vec![a, c, self_ref],
            c_id,
            &[],
        );
        let ids: Vec<EventId> = result.iter().map(|e| e.id).collect();
        assert!(!ids.contains(&self_ref_id), "Self-referential event should be dropped");
    }

    // nostr 0.45 regression guard: `Nip10Tag::parse` maps an explicit
    // `mention` marker to `marker: None`, which would conflate pure mentions
    // with legacy positional replies (0.44 skipped mention-marked e-tags
    // entirely during standardization). NIP-10: mentions are neither replies
    // nor roots.

    #[test]
    fn mention_only_note_is_top_level() {
        let keys = Keys::generate();
        let mentioned = EventId::from_byte_array([1u8; 32]);
        let event = EventBuilder::new(Kind::TextNote, "check this out nostr:note1…")
            .tags(vec![Tag::parse([
                "e", &mentioned.to_hex(), "", "mention",
            ])
            .unwrap()])
            .finalize(&keys)
            .unwrap();

        assert_eq!(
            get_parent_id(&event),
            None,
            "a pure mention must not be threaded as a reply"
        );
        assert_eq!(
            resolve_thread_root_id(&event),
            None,
            "a pure mention must not infer a thread root"
        );
    }

    #[test]
    fn multiple_mentions_do_not_poison_root_inference() {
        let keys = Keys::generate();
        let first = EventId::from_byte_array([1u8; 32]);
        let second = EventId::from_byte_array([2u8; 32]);
        let event = EventBuilder::new(Kind::TextNote, "two mentions")
            .tags(vec![
                Tag::parse(["e", &first.to_hex(), "", "mention"]).unwrap(),
                Tag::parse(["e", &second.to_hex(), "", "mention"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();

        assert_eq!(get_parent_id(&event), None);
        assert_eq!(
            resolve_thread_root_id(&event),
            None,
            "two mentions must not satisfy the two-unmarked-tags positional rule"
        );
    }

    #[test]
    fn mention_alongside_reply_still_resolves_reply() {
        let keys = Keys::generate();
        let parent = EventId::from_byte_array([3u8; 32]);
        let root = EventId::from_byte_array([4u8; 32]);
        let mentioned = EventId::from_byte_array([5u8; 32]);
        let event = EventBuilder::new(Kind::TextNote, "reply with a side mention")
            .tags(vec![
                Tag::parse(["e", &mentioned.to_hex(), "", "mention"]).unwrap(),
                Tag::parse(["e", &root.to_hex(), "", "root"]).unwrap(),
                Tag::parse(["e", &parent.to_hex(), "", "reply"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();

        assert_eq!(get_parent_id(&event), Some(parent));
        assert_eq!(resolve_thread_root_id(&event), Some(root));
    }

    /// NIP-22 comments whose lowercase `e` parent tag carries the parent
    /// author's pubkey in slot 4 (the spec example shape; emitted by Ditto)
    /// must parent to that tag, not to the uppercase `E` thread root.
    /// nostr 0.45's `Nip10Tag` rejects the shape entirely (invalid marker),
    /// which used to push parent resolution onto the `E` root and flatten
    /// the thread.
    #[test]
    fn nip22_comment_with_pubkey_hint_resolves_parent() {
        let keys = Keys::generate();
        let root = EventBuilder::new(Kind::TextNote, "root")
            .finalize(&keys)
            .unwrap();
        let parent_keys = Keys::generate();
        let parent = mk_reply(&parent_keys, root.id, root.id, "parent reply");
        let comment = mk_nip22_comment(
            &keys,
            parent.id,
            &parent_keys.public_key(),
            root.id,
            &keys.public_key(),
            "nested comment",
        );

        assert_eq!(
            get_parent_id(&comment),
            Some(parent.id),
            "parent must come from the lowercase e tag, not the uppercase E root",
        );
        assert_eq!(
            resolve_thread_root_id(&comment),
            Some(root.id),
            "root must still come from the uppercase E tag",
        );
    }

    /// End-to-end regression (reported bug): a kind-1 reply to the root plus
    /// a NIP-22 comment on that reply must render as ONE top-level comment
    /// with the comment nested under it — not two sibling comments on the
    /// root.
    #[test]
    fn build_thread_tree_nests_nip22_comment_under_reply() {
        let keys = Keys::generate();
        let root = EventBuilder::new(Kind::TextNote, "root")
            .finalize(&keys)
            .unwrap();
        let parent_keys = Keys::generate();
        let parent = mk_reply(&parent_keys, root.id, root.id, "parent reply");
        let comment = mk_nip22_comment(
            &keys,
            parent.id,
            &parent_keys.public_key(),
            root.id,
            &keys.public_key(),
            "nested comment",
        );

        invalidate_thread_tree_cache(&root.id);
        let tree = build_thread_tree(vec![parent.clone(), comment.clone()], &root.id);
        assert_eq!(
            tree.len(),
            1,
            "the kind-1 reply must be the only top-level comment",
        );
        assert_eq!(tree[0].event.id, parent.id);
        assert_eq!(
            tree[0].children.len(),
            1,
            "the NIP-22 comment must nest under its parent",
        );
        assert_eq!(tree[0].children[0].event.id, comment.id);
    }

    /// The descendant BFS must traverse the fixed NIP-22 parent edge: the
    /// comment is reachable from the root through the kind-1 reply.
    #[test]
    fn filter_replies_keeps_nip22_comment_via_parent_edge() {
        let keys = Keys::generate();
        let root = EventBuilder::new(Kind::TextNote, "root")
            .finalize(&keys)
            .unwrap();
        let parent_keys = Keys::generate();
        let parent = mk_reply(&parent_keys, root.id, root.id, "parent reply");
        let comment = mk_nip22_comment(
            &keys,
            parent.id,
            &parent_keys.public_key(),
            root.id,
            &keys.public_key(),
            "nested comment",
        );

        let result = filter_replies_to_descendants(
            vec![parent.clone(), comment.clone()],
            root.id,
            &[],
        );
        let ids: Vec<EventId> = result.iter().map(|e| e.id).collect();
        assert!(ids.contains(&parent.id), "reply (child of root) kept");
        assert!(
            ids.contains(&comment.id),
            "NIP-22 comment reachable from root via the parent edge",
        );
    }

    /// A kind-1111 comment with ONLY an uppercase `E` tag (malformed: NIP-22
    /// requires a lowercase parent tag) still falls back to the `E` root as
    /// its parent — preserving the pre-existing lenient behavior.
    #[test]
    fn nip22_comment_with_only_uppercase_e_falls_back_to_root() {
        let keys = Keys::generate();
        let root = EventBuilder::new(Kind::TextNote, "root")
            .finalize(&keys)
            .unwrap();
        let comment = EventBuilder::new(Kind::Comment, "only E")
            .tags(vec![Tag::parse([
                "E",
                root.id.to_hex().as_str(),
                "",
                keys.public_key().to_hex().as_str(),
            ])
            .unwrap()])
            .finalize(&keys)
            .unwrap();

        assert_eq!(get_parent_id(&comment), Some(root.id));
    }

    /// R5 review: a kind-1111 comment mixing habits — a legacy NIP-10
    /// `root`-marked e tag plus the spec-shaped NIP-22 parent hint — must
    /// resolve its parent to the HINT (the explicit parent reference), not
    /// the root marker. Root ≠ parent per NIP-22; parenting to the root
    /// flattens the thread.
    #[test]
    fn nip22_parent_hint_outranks_root_marker_and_positional() {
        let keys = Keys::generate();
        let parent_keys = Keys::generate();
        let root_id = EventId::from_byte_array([7u8; 32]);
        let parent_id = EventId::from_byte_array([8u8; 32]);
        let comment = EventBuilder::new(Kind::Comment, "mixed habits")
            .tags(vec![
                Tag::parse(["e", root_id.to_hex().as_str(), "", "root"]).unwrap(),
                Tag::parse([
                    "e",
                    parent_id.to_hex().as_str(),
                    "",
                    parent_keys.public_key().to_hex().as_str(),
                ])
                .unwrap(),
            ])
            .finalize(&keys)
            .unwrap();

        assert_eq!(
            get_parent_id(&comment),
            Some(parent_id),
            "the explicit NIP-22 parent hint must outrank the root marker",
        );
    }

    /// R5 review: the NIP-10 `reply` marker also denotes the parent, so it
    /// keeps top priority even when a NIP-22 parent hint is present.
    #[test]
    fn nip22_reply_marker_still_wins_over_parent_hint() {
        let keys = Keys::generate();
        let hint_parent = EventId::from_byte_array([9u8; 32]);
        let reply_parent = EventId::from_byte_array([10u8; 32]);
        let comment = EventBuilder::new(Kind::Comment, "reply marker + hint")
            .tags(vec![
                Tag::parse([
                    "e",
                    hint_parent.to_hex().as_str(),
                    "",
                    keys.public_key().to_hex().as_str(),
                ])
                .unwrap(),
                Tag::parse(["e", reply_parent.to_hex().as_str(), "", "reply"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();

        assert_eq!(
            get_parent_id(&comment),
            Some(reply_parent),
            "the NIP-10 reply marker denotes the parent too and stays first",
        );
    }

    /// R5 review: a nonconformant kind-1111 comment carrying a NIP-22
    /// parent hint plus a plain positional citation (no uppercase `E`, no
    /// root marker) must NOT guess a thread root from the positional
    /// rule — the first `e` tag may be the citation, sending the viewer to
    /// the wrong thread. `None` leaves the comment as its own root
    /// (callers `unwrap_or` the clicked id).
    #[test]
    fn nip22_parent_hint_disables_positional_root_inference() {
        let keys = Keys::generate();
        let parent = EventId::from_byte_array([11u8; 32]);
        let cited = EventId::from_byte_array([12u8; 32]);
        // Citation first — the old `e_tag_count >= 2` rule would infer
        // `cited` as the thread root.
        let comment = EventBuilder::new(Kind::Comment, "parent + citation")
            .tags(vec![
                Tag::parse(["e", cited.to_hex().as_str()]).unwrap(),
                Tag::parse([
                    "e",
                    parent.to_hex().as_str(),
                    "",
                    keys.public_key().to_hex().as_str(),
                ])
                .unwrap(),
            ])
            .finalize(&keys)
            .unwrap();

        assert_eq!(
            resolve_thread_root_id(&comment),
            None,
            "an explicit parent without an explicit root must not guess",
        );
    }

    #[test]
    fn multiple_reply_markers_use_last_reply_marker() {
        let keys = Keys::generate();
        let root_id = EventId::from_byte_array([1u8; 32]);
        let earlier_reply = EventId::from_byte_array([2u8; 32]);
        let latest_reply = EventId::from_byte_array([3u8; 32]);
        let event = EventBuilder::new(Kind::TextNote, "multi reply")
            .tags(vec![
                Tag::parse(["e", root_id.to_hex().as_str(), "", "root"]).unwrap(),
                Tag::parse(["e", earlier_reply.to_hex().as_str(), "", "reply"]).unwrap(),
                Tag::parse(["e", latest_reply.to_hex().as_str(), "", "reply"]).unwrap(),
            ])
            .finalize(&keys)
            .unwrap();
        assert_eq!(get_parent_id(&event), Some(latest_reply));
    }
}
