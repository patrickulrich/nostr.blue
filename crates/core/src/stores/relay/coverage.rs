//! Relay coverage map and three-tier relay resolver
//!
//! Builds a pubkey → relay URLs mapping from observed NIP-65 events, database queries,
//! and network fetches. Supplements the SDK's gossip model for targeted fetches.
//!
//! # Three-tier resolution
//!
//! 1. In-memory `RELAY_COVERAGE` cache (instant, session-only)
//! 2. SDK database via `relay_list(pubkey)` (instant, persistent across sessions)
//! 3. Network fetch of kind 10002 (slow, populates both tiers above)
//!
//! # Fallback
//!
//! When no NIP-65 data exists, uses event provenance (which relay delivered a user's
//! events) and p-tag relay hints as fallback relay sources.
use nostrblue_protocol::CompactSortExt;
use crate::stores::nostr_client;
use crate::stores::relay::nip65::{
    fetch_events_from_indexers, parse_relay_list_event, wait_for_indexer_connected,
    USER_RELAY_METADATA, DEFAULT_NIP65_RELAYS,
};
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use std::sync::{LazyLock, Mutex as StdMutex};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EphemeralConnectOutcome {
    /// Leader added the relay and connected; waiter slots were transferred into `in_use`.
    ConnectedEphemeral,
    /// Relay turned out to be a pre-existing pool member; waiter slots were NOT added to `in_use`.
    ConnectedPreExisting,
    /// Connect failed or leader was cancelled; waiter slots were NOT added to `in_use`.
    Failed,
}

struct EphemeralConnectingEntry {
    attempt_id: u64,
    tx: tokio::sync::watch::Sender<Option<EphemeralConnectOutcome>>,
    waiters: usize,
}

#[derive(Default)]
struct EphemeralState {
    generation: u64,
    next_attempt_id: u64,
    in_use: std::collections::HashMap<String, usize>,
    connecting: std::collections::HashMap<String, EphemeralConnectingEntry>,
}

/// Tracks relay URLs claimed or currently being connected by
/// `connect_ephemeral_relays`, scoped to the active `client_generation` so
/// concurrent callers await in-flight connects and safely share ephemeral
/// relays without evicting a relay while another caller still holds a claim.
static EPHEMERAL_STATE: LazyLock<StdMutex<EphemeralState>> =
    LazyLock::new(|| StdMutex::new(EphemeralState::default()));

fn lock_ephemeral_state() -> std::sync::MutexGuard<'static, EphemeralState> {
    let mut guard = EPHEMERAL_STATE.lock().unwrap_or_else(|e| e.into_inner());
    let cur_gen = crate::stores::nostr_client::client_generation();
    if guard.generation != cur_gen {
        guard.generation = cur_gen;
        guard.in_use.clear();
        guard.connecting.clear();
    }
    guard
}

/// Canonical relay URL string for coverage maps and ranking: lowercased
/// scheme/host, default port stripped, and root-only trailing `/` omitted so
/// `"wss://relay.example"` and `"wss://relay.example/"` always collapse to one
/// entry while preserving non-root paths.
fn canonical_relay_url(raw: &str) -> String {
    let trimmed = raw.trim();
    match nostr::types::url::Url::parse(trimmed) {
        Ok(parsed) => {
            let s = parsed.to_string();
            if parsed.path() == "/" && parsed.query().is_none() && parsed.fragment().is_none() {
                s.strip_suffix('/').unwrap_or(&s).to_string()
            } else {
                s
            }
        }
        Err(_) => trimmed.to_string(),
    }
}

/// Per-pubkey NIP-65 relay entry preserving read vs write marker semantics so
/// Tier-1 lookups for `RelayPurpose::Read` never poison `RelayPurpose::Write`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserRelayEntry {
    pub read: Vec<String>,
    pub write: Vec<String>,
    /// Source kind-10002 `created_at` timestamp (0 for unmarked/fallback entries).
    pub created_at: u64,
}

impl UserRelayEntry {
    #[cfg(any(test, feature = "test-support"))]
    fn from_unmarked_urls(urls: Vec<String>) -> Self {
        let mut normalized = Vec::with_capacity(urls.len());
        for url in urls {
            let canon = canonical_relay_url(&url);
            if !normalized.contains(&canon) {
                normalized.push(canon);
            }
        }
        Self {
            read: normalized.clone(),
            write: normalized,
            created_at: 0,
        }
    }

    fn from_configs_with_ts(
        configs: &[crate::stores::relay::nip65::RelayConfig],
        created_at: u64,
    ) -> Self {
        let mut read = Vec::new();
        let mut write = Vec::new();
        for cfg in configs {
            if !is_connectable_relay_url(&cfg.url) {
                continue;
            }
            let canon = canonical_relay_url(&cfg.url);
            if cfg.read && !read.contains(&canon) {
                read.push(canon.clone());
            }
            if cfg.write && !write.contains(&canon) {
                write.push(canon);
            }
        }
        Self {
            read,
            write,
            created_at,
        }
    }

    fn from_relays_map(
        relays_map: &std::collections::HashMap<RelayUrl, Option<RelayMetadata>>,
    ) -> Self {
        Self::from_relays_map_with_ts(relays_map, 0)
    }

    fn from_relays_map_with_ts(
        relays_map: &std::collections::HashMap<RelayUrl, Option<RelayMetadata>>,
        created_at: u64,
    ) -> Self {
        let mut read = Vec::new();
        let mut write = Vec::new();
        for (url, marker) in relays_map {
            let url_str = url.to_string();
            if !is_connectable_relay_url(&url_str) {
                continue;
            }
            let canon = canonical_relay_url(&url_str);
            let is_read = marker.is_none() || matches!(marker, Some(RelayMetadata::Read));
            let is_write = marker.is_none() || matches!(marker, Some(RelayMetadata::Write));
            if is_read && !read.contains(&canon) {
                read.push(canon.clone());
            }
            if is_write && !write.contains(&canon) {
                write.push(canon);
            }
        }
        Self {
            read,
            write,
            created_at,
        }
    }

    fn is_empty(&self) -> bool {
        self.read.is_empty() && self.write.is_empty()
    }

    fn all_urls(&self) -> Vec<String> {
        let mut all = self.write.clone();
        for url in &self.read {
            if !all.contains(url) {
                all.push(url.clone());
            }
        }
        all
    }

    fn for_purpose(&self, purpose: RelayPurpose) -> Vec<String> {
        match purpose {
            RelayPurpose::Read => self.read.clone(),
            RelayPurpose::Write => self.write.clone(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RelayCoverageMap {
    user_relays: std::collections::HashMap<String, UserRelayEntry>,
    provenance: std::collections::HashMap<String, Vec<String>>,
    hints: std::collections::HashMap<String, Vec<String>>,
}

/// Per-map cap on tracked pubkeys. Each map is a session accelerator beside
/// the SDK database (tier 2) and the network (tier 3), both of which refill
/// an evicted pubkey on demand — so eviction is arbitrary (whichever key the
/// iterator yields first) rather than least-recently-used.
pub const MAX_TRACKED_PUBKEYS: usize = 5000;

/// Make room for a new `key` in `map` when it is at [`MAX_TRACKED_PUBKEYS`].
fn evict_if_at_cap<V>(map: &mut std::collections::HashMap<String, V>, key: &str) {
    if !map.contains_key(key) && map.len() >= MAX_TRACKED_PUBKEYS
        && let Some(victim) = map.keys().next().cloned() {
            map.remove(&victim);
        }
}

pub static RELAY_COVERAGE: GlobalSignal<RelayCoverageMap> =
    Signal::global(RelayCoverageMap::default);

/// Reactive outbox plan for the signed-in user's followed authors (`A1`).
///
/// Maps each selected relay (prioritizing already-connected `READ` relays, then
/// bounded `GOSSIP` relays via greedy set-cover) to the exact subset of
/// followed authors assigned to it, plus any `uncovered_authors` folded onto
/// the user's connected `READ` relays on cold boot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FollowOutboxPlan {
    pub relay_authors: Vec<(RelayUrl, Vec<PublicKey>)>,
    pub uncovered_authors: Vec<PublicKey>,
    pub version: u64,
}

pub static FOLLOW_OUTBOX_PLAN: GlobalSignal<FollowOutboxPlan> =
    Signal::global(FollowOutboxPlan::default);

/// Platform-appropriate cap on total outbox relays kept warm for Home
/// following feeds (leaves plenty of headroom under WASM's `max_relays(100)`).
pub const FOLLOW_OUTBOX_MAX_RELAYS: usize = {
    #[cfg(target_arch = "wasm32")]
    {
        25
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        35
    }
};

impl RelayCoverageMap {
    /// Rank relay URLs by how many of `authors` they cover, descending.
    ///
    /// Coverage sources: NIP-65 lists (`user_relays`), event provenance, and
    /// p-tag relay hints. Each relay counts at most once per author, so a
    /// relay appearing in several sources for the same author doesn't inflate
    /// its rank. Ties break by URL ascending so the output is deterministic.
    ///
    /// Used to pick a bounded set of negentropy sync targets for the
    /// following feed — see `feed_loaders::sync_following_feed_page`.
    pub fn top_relays_by_author_coverage(
        &self,
        authors: &[PublicKey],
        limit: usize,
    ) -> Vec<String> {
        if limit == 0 || authors.is_empty() {
            return Vec::new();
        }
        let wanted: std::collections::HashSet<String> =
            authors.iter().map(|p| p.to_hex()).collect();
        let mut counts: std::collections::HashMap<String, usize> =
            std::collections::HashMap::new();
        for author in &wanted {
            // Count each canonical relay at most once per author across NIP-65
            // write (falling back to read if write is empty), provenance, and hints.
            let mut per_author: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            if let Some(entry) = self.user_relays.get(author.as_str()) {
                let iter_slice = if !entry.write.is_empty() {
                    &entry.write
                } else {
                    &entry.read
                };
                for url in iter_slice {
                    let canon = canonical_relay_url(url);
                    if per_author.insert(canon.clone()) {
                        *counts.entry(canon).or_default() += 1;
                    }
                }
            }
            if let Some(relays) = self.provenance.get(author.as_str()) {
                for url in relays {
                    let canon = canonical_relay_url(url);
                    if per_author.insert(canon.clone()) {
                        *counts.entry(canon).or_default() += 1;
                    }
                }
            }
            if let Some(relays) = self.hints.get(author.as_str()) {
                for url in relays {
                    let canon = canonical_relay_url(url);
                    if per_author.insert(canon.clone()) {
                        *counts.entry(canon).or_default() += 1;
                    }
                }
            }
        }
        let mut ranked: Vec<(String, usize)> = counts.into_iter().collect();
        ranked.sort_compact_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked
            .into_iter()
            .take(limit)
            .map(|(url, _)| url)
            .collect()
    }

    /// Two-pass greedy set-cover outbox planner.
    ///
    /// Computes an explicit `Vec<(RelayUrl, Vec<PublicKey>)>` covering each
    /// author on up to `relays_per_author` relays while capping total relays at
    /// `max_relays`. Unlike `nostr-sdk`'s `GossipRelayResolver` (which
    /// overwrites `BTreeSet<PublicKey>` when merging colliding relay URLs from
    /// hints/most_received), this accumulates every covered author per selected
    /// relay without dropping any pubkey.
    pub fn compute_outbox_plan(
        &self,
        authors: &[PublicKey],
        relays_per_author: usize,
        max_relays: usize,
    ) -> Vec<(RelayUrl, Vec<PublicKey>)> {
        use std::collections::{BTreeMap, BTreeSet, HashMap};

        if authors.is_empty() || relays_per_author == 0 || max_relays == 0 {
            return Vec::new();
        }

        // Deduplicate authors deterministically.
        let unique_authors: Vec<PublicKey> = {
            let set: BTreeSet<PublicKey> = authors.iter().copied().collect();
            set.into_iter().collect()
        };

        // Pass 1: invert author -> candidate write relays into relay -> authors set.
        let mut relay_to_authors: BTreeMap<RelayUrl, BTreeSet<PublicKey>> = BTreeMap::new();
        for pk in &unique_authors {
            let hex = pk.to_hex();
            let mut candidates: Vec<&str> = Vec::new();
            if let Some(entry) = self.user_relays.get(&hex) {
                let slice = if !entry.write.is_empty() {
                    &entry.write
                } else {
                    &entry.read
                };
                for url in slice {
                    candidates.push(url.as_str());
                }
            }
            if candidates.is_empty() {
                if let Some(prov) = self.provenance.get(&hex) {
                    for url in prov {
                        candidates.push(url.as_str());
                    }
                }
                if let Some(hints) = self.hints.get(&hex) {
                    for url in hints {
                        candidates.push(url.as_str());
                    }
                }
            }
            for raw_url in candidates {
                let canon = canonical_relay_url(raw_url);
                if !is_connectable_relay_url(&canon) {
                    continue;
                }
                if let Ok(parsed) = RelayUrl::parse(&canon) {
                    relay_to_authors.entry(parsed).or_default().insert(*pk);
                }
            }
        }

        if relay_to_authors.is_empty() {
            return Vec::new();
        }

        // Pass 2: greedy set cover picking the relay that covers the most
        // currently under-covered authors (ties break by RelayUrl ascending).
        let mut coverage_count: HashMap<PublicKey, usize> =
            unique_authors.iter().map(|pk| (*pk, 0usize)).collect();
        let mut remaining = relay_to_authors;
        let mut plan: Vec<(RelayUrl, Vec<PublicKey>)> = Vec::new();

        while plan.len() < max_relays && !remaining.is_empty() {
            let best = remaining
                .iter()
                .map(|(url, pks)| {
                    let gain = pks
                        .iter()
                        .filter(|pk| {
                            coverage_count
                                .get(pk)
                                .copied()
                                .unwrap_or(0)
                                < relays_per_author
                        })
                        .count();
                    (url, gain)
                })
                .filter(|(_, gain)| *gain > 0)
                .max_by(|(url_a, gain_a), (url_b, gain_b)| {
                    gain_a.cmp(gain_b).then_with(|| url_b.cmp(url_a))
                })
                .map(|(url, _)| url.clone());

            let Some(chosen_url) = best else {
                break;
            };
            let Some(covered_authors) = remaining.remove(&chosen_url) else {
                break;
            };
            let assigned: Vec<PublicKey> = covered_authors.into_iter().collect();
            for pk in &assigned {
                if let Some(c) = coverage_count.get_mut(pk) {
                    *c += 1;
                }
            }
            plan.push((chosen_url, assigned));
        }

        plan
    }

    /// Full reactive outbox planner (`A1`) incorporating:
    /// 1. E2E single-relay collapse (`e2e_relay`),
    /// 2. Blocked & refused relay subtraction,
    /// 3. Preference for already-connected `READ` relays (zero extra sockets),
    /// 4. Greedy set-cover up to `max_relays` (`<=25` WASM / `<=35` native),
    /// 5. Fallback folding of uncovered authors onto `connected_read_relays`
    ///    so cold boots never drop authors lacking NIP-65 records yet.
    pub fn compute_follow_outbox_plan(
        &self,
        authors: &[PublicKey],
        connected_read_relays: &[RelayUrl],
        blocked_relays: &std::collections::HashSet<String>,
        e2e_relay: Option<&RelayUrl>,
        relays_per_author: usize,
        max_relays: usize,
    ) -> FollowOutboxPlan {
        use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

        if authors.is_empty() || relays_per_author == 0 || max_relays == 0 {
            return FollowOutboxPlan::default();
        }
        let unique_authors: Vec<PublicKey> = {
            let set: BTreeSet<PublicKey> = authors.iter().copied().collect();
            set.into_iter().collect()
        };

        // E2E mode: collapse the entire follow set onto the single test relay.
        if let Some(e2e) = e2e_relay {
            return FollowOutboxPlan {
                relay_authors: vec![(e2e.clone(), unique_authors)],
                uncovered_authors: Vec::new(),
                version: 0,
            };
        }

        let blocked_keys: HashSet<String> = blocked_relays
            .iter()
            .map(|u| crate::services::admission_policy::relay_key(u))
            .collect();
        let is_allowed = |url: &RelayUrl| -> bool {
            let key = crate::services::admission_policy::relay_key(url.as_str());
            !blocked_keys.contains(&key)
                && !crate::stores::relay::refusal::is_recently_refused(url)
                && is_connectable_relay_url(url.as_str())
        };

        let connected_read_set: HashSet<RelayUrl> = connected_read_relays
            .iter()
            .filter(|u| is_allowed(u))
            .cloned()
            .collect();

        // Pass 1: invert author -> allowed candidate write relays.
        let mut relay_to_authors: BTreeMap<RelayUrl, BTreeSet<PublicKey>> = BTreeMap::new();
        for pk in &unique_authors {
            let hex = pk.to_hex();
            let mut candidates: Vec<&str> = Vec::new();
            if let Some(entry) = self.user_relays.get(&hex) {
                let slice = if !entry.write.is_empty() {
                    &entry.write
                } else {
                    &entry.read
                };
                for url in slice {
                    candidates.push(url.as_str());
                }
            }
            if candidates.is_empty() {
                if let Some(prov) = self.provenance.get(&hex) {
                    for url in prov {
                        candidates.push(url.as_str());
                    }
                }
                if let Some(hints) = self.hints.get(&hex) {
                    for url in hints {
                        candidates.push(url.as_str());
                    }
                }
            }
            for raw_url in candidates {
                let canon = canonical_relay_url(raw_url);
                if let Ok(parsed) = RelayUrl::parse(&canon)
                    && is_allowed(&parsed)
                {
                    relay_to_authors.entry(parsed).or_default().insert(*pk);
                }
            }
        }

        let mut coverage_count: HashMap<PublicKey, usize> =
            unique_authors.iter().map(|pk| (*pk, 0usize)).collect();
        let mut selected: BTreeMap<RelayUrl, BTreeSet<PublicKey>> = BTreeMap::new();
        let mut remaining = relay_to_authors;

        // Pass 2a: prefer already-connected READ relays that cover >= 1 author
        // (zero additional WebSocket connections).
        let mut connected_candidates: Vec<RelayUrl> = remaining
            .keys()
            .filter(|u| connected_read_set.contains(*u))
            .cloned()
            .collect();
        connected_candidates.sort();
        for url in connected_candidates {
            if selected.len() >= max_relays {
                break;
            }
            if let Some(covered) = remaining.remove(&url) {
                for pk in &covered {
                    if let Some(c) = coverage_count.get_mut(pk) {
                        *c += 1;
                    }
                }
                selected.insert(url, covered);
            }
        }

        // Pass 2b: greedy set-cover over remaining outbox relays up to `max_relays`.
        while selected.len() < max_relays && !remaining.is_empty() {
            let best = remaining
                .iter()
                .map(|(url, pks)| {
                    let gain = pks
                        .iter()
                        .filter(|pk| coverage_count.get(pk).copied().unwrap_or(0) < relays_per_author)
                        .count();
                    (url, gain)
                })
                .filter(|(_, gain)| *gain > 0)
                .max_by(|(url_a, gain_a), (url_b, gain_b)| {
                    gain_a.cmp(gain_b).then_with(|| url_b.cmp(url_a))
                })
                .map(|(url, _)| url.clone());
            let Some(chosen) = best else {
                break;
            };
            let Some(covered) = remaining.remove(&chosen) else {
                break;
            };
            for pk in &covered {
                if let Some(c) = coverage_count.get_mut(pk) {
                    *c += 1;
                }
            }
            selected.insert(chosen, covered);
        }

        // Pass 3: fold any uncovered authors onto connected READ relays so cold
        // start / missing kind-10002 never drops followed authors. Connected
        // READ relays already have open sockets (zero extra connections), so
        // never drop uncovered authors just because Pass 2b filled `max_relays`.
        let uncovered_authors: Vec<PublicKey> = unique_authors
            .iter()
            .copied()
            .filter(|pk| coverage_count.get(pk).copied().unwrap_or(0) == 0)
            .collect();
        if !uncovered_authors.is_empty() && !connected_read_set.is_empty() {
            let mut fallback_reads: Vec<RelayUrl> = connected_read_set.into_iter().collect();
            fallback_reads.sort();
            for read_url in fallback_reads {
                selected
                    .entry(read_url)
                    .or_default()
                    .extend(uncovered_authors.iter().copied());
            }
        }

        let relay_authors = selected
            .into_iter()
            .filter(|(_, set)| !set.is_empty())
            .map(|(url, set)| (url, set.into_iter().collect()))
            .collect();
        FollowOutboxPlan {
            relay_authors,
            uncovered_authors,
            version: 0,
        }
    }
}

/// Which relay purpose to filter for when resolving a user's relays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayPurpose {
    Read,
    Write,
}

fn extract_relays_from_map(
    relays_map: &std::collections::HashMap<RelayUrl, Option<RelayMetadata>>,
    purpose: RelayPurpose,
) -> Vec<String> {
    relays_map
        .iter()
        .filter(|(_, marker)| match purpose {
            RelayPurpose::Read => marker.is_none() || matches!(marker, Some(RelayMetadata::Read)),
            RelayPurpose::Write => {
                marker.is_none() || matches!(marker, Some(RelayMetadata::Write))
            }
        })
        .map(|(url, _)| url.to_string())
        .collect()
}

fn fallback_relays_for(pubkey: &str) -> Vec<String> {
    let coverage = RELAY_COVERAGE.peek();
    let mut relays = Vec::new();
    if let Some(prov) = coverage.provenance.get(pubkey) {
        relays.extend(prov.clone());
    }
    if let Some(hints) = coverage.hints.get(pubkey) {
        for h in hints {
            if !relays.contains(h) {
                relays.push(h.clone());
            }
        }
    }
    if relays.is_empty() {
        DEFAULT_NIP65_RELAYS.iter().map(|s| s.to_string()).collect()
    } else {
        relays
    }
}

/// Merge supplementary relay hints (`nprofile` / `p`-tag hints) behind
/// authoritative NIP-65 relays without duplicating canonical URLs and capped
/// at 3 extra hints so hint lists never bloat ephemeral relay connections.
pub fn append_supplementary_hints(pubkey: &str, mut urls: Vec<String>) -> Vec<String> {
    let hints: Vec<String> = RELAY_COVERAGE
        .peek()
        .hints
        .get(pubkey)
        .cloned()
        .unwrap_or_default();
    if hints.is_empty() {
        return urls;
    }
    let mut seen: std::collections::HashSet<String> =
        urls.iter().map(|u| canonical_relay_url(u)).collect();
    let mut added = 0usize;
    for hint in hints {
        if added >= 3 {
            break;
        }
        let canon = canonical_relay_url(&hint);
        if is_connectable_relay_url(&canon) && seen.insert(canon.clone()) {
            urls.push(canon);
            added += 1;
        }
    }
    urls
}

/// Three-tier relay resolver.
///
/// 1. In-memory cache → instant
/// 2. SDK database `relay_list()` → instant, persistent
/// 3. Network fetch → slow, populates both tiers
///
/// Supplementary hints (such as `nprofile` relay hints) merge behind resolved
/// NIP-65 relays instead of shadowing them. Falls back to event provenance +
/// hints when no NIP-65 data exists.
pub async fn resolve_user_relays(pubkey: &str, purpose: RelayPurpose) -> Vec<String> {
    {
        let coverage = RELAY_COVERAGE.peek();
        if let Some(entry) = coverage.user_relays.get(pubkey) {
            let matched = entry.for_purpose(purpose);
            if !matched.is_empty() {
                drop(coverage);
                return append_supplementary_hints(pubkey, matched);
            }
        }
    }

    if let Some(client) = nostr_client::get_client()
        && let Ok(pk) = PublicKey::from_hex(pubkey) {
            let filter = Filter::new().kind(Kind::RelayList).author(pk);
            if let Ok(events) = client.database().query(filter).await {
                // Kind 10002 is replaceable: keep the newest event (NIP-01 tie-break)
                let newest = events
                    .into_iter()
                    .max_by_key(|event| (event.created_at, std::cmp::Reverse(event.id)));
                if let Some(event) = newest {
                    let relays_map: std::collections::HashMap<
                        RelayUrl,
                        Option<RelayMetadata>,
                    > = nostr::nips::nip65::extract_relay_list(&event).collect();
                    if !relays_map.is_empty() {
                        // Record the full Read+Write structure with its NIP-65
                        // timestamp so undated hints cannot overwrite it later.
                        record_user_relay_entry(
                            pubkey,
                            UserRelayEntry::from_relays_map_with_ts(
                                &relays_map,
                                event.created_at.as_secs(),
                            ),
                        );
                        let urls = extract_relays_from_map(&relays_map, purpose);
                        if !urls.is_empty() {
                            let pk_bg = pubkey.to_string();
                            crate::platform::spawn::spawn_forever_catch_unwind(
                                "coverage_refresh_10002",
                                async move {
                                    let _ = refresh_10002_from_network(&pk_bg).await;
                                },
                            );
                            return append_supplementary_hints(pubkey, urls);
                        }
                    }
                }
            }
        }

    match fetch_10002_from_network(pubkey, purpose).await {
        Some(urls) => append_supplementary_hints(pubkey, urls),
        None => fallback_relays_for(pubkey),
    }
}

/// Fetch kind 10002 from network for a single pubkey, recording full NIP-65
/// read/write markers and returning URLs matching `purpose`.
async fn fetch_10002_from_network(pubkey: &str, purpose: RelayPurpose) -> Option<Vec<String>> {
    let client = nostr_client::get_client()?;
    let pk = PublicKey::from_hex(pubkey).ok()?;
    let filter = Filter::new().author(pk).kind(Kind::RelayList).limit(1);
    let result = super::nip65::fetch_events_from_indexers(&client, filter, Duration::from_secs(5)).await;
    match result {
        Ok(events) => {
            if let Some(event) = events
                .into_iter()
                .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
            {
                let relays = parse_relay_list_event(&event);
                let entry = UserRelayEntry::from_configs_with_ts(&relays, event.created_at.as_secs());
                if !entry.is_empty() {
                    let matched = entry.for_purpose(purpose);
                    record_user_relay_entry(pubkey, entry);
                    if !matched.is_empty() {
                        return Some(matched);
                    }
                }
            }
            None
        }
        Err(e) => {
            log::debug!("Failed to fetch 10002 for {}: {}", pubkey, e);
            None
        }
    }
}

/// Background refresh: fetch kind 10002 from network to update cache.
///
/// Same indexer-routed query as [`fetch_10002_from_network`].
async fn refresh_10002_from_network(pubkey: &str) -> Option<Vec<String>> {
    let client = nostr_client::get_client()?;
    let pk = PublicKey::from_hex(pubkey).ok()?;
    let filter = Filter::new().author(pk).kind(Kind::RelayList).limit(1);
    match super::nip65::fetch_events_from_indexers(&client, filter, Duration::from_secs(5)).await {
        Ok(events) => {
            if let Some(event) = events
                .into_iter()
                .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
            {
                let relays = parse_relay_list_event(&event);
                let entry = UserRelayEntry::from_configs_with_ts(&relays, event.created_at.as_secs());
                if !entry.is_empty() {
                    let urls = entry.all_urls();
                    record_user_relay_entry(pubkey, entry);
                    return Some(urls);
                }
            }
            None
        }
        Err(_) => None,
    }
}

/// Whether a remote/untrusted relay URL is publicly connectable:
/// - Active compile-time-gated E2E relay override (`is_active_e2e_relay_url`).
/// - `.onion` hosts (`ws://` or `wss://`) ONLY when a native SOCKS5/Tor proxy
///   is configured.
/// - Clearnet relays MUST use `wss://` AND target a public internet host
///   (`is_public_relay_url`, rejecting loopback, RFC1918, link-local, metadata,
///   `localhost`, `*.localhost`, `*.local`, and IPv4-mapped private IPv6).
/// - Never allows embedded credentials or `LOCAL_RELAYS` bypass (used by
///   `EphemeralAdmissionPolicy`, `ephemeral_client`, and untrusted relay hints).
pub fn is_connectable_public_relay_url(url: &str) -> bool {
    if crate::stores::relay::e2e_override::is_active_e2e_relay_url(url) {
        return true;
    }
    let proxy_enabled = crate::stores::nostr_client::is_native_proxy_configured();
    let Ok(parsed) = nostr::types::url::RelayUrl::parse(url) else {
        return false;
    };
    let Ok(std_url) = url::Url::parse(url) else {
        return false;
    };
    if !std_url.username().is_empty() || std_url.password().is_some() {
        return false;
    }
    if parsed
        .domain()
        .is_some_and(crate::platform::http::is_onion_host)
    {
        return proxy_enabled;
    }
    parsed.scheme().is_secure() && crate::utils::relay::is_public_relay_url(url)
}

/// Whether a relay URL may be dialed by the main relay pool:
/// accepts any [`is_connectable_public_relay_url`] PLUS explicitly
/// user-configured entries in `LOCAL_RELAYS` (excluding `.onion` without an
/// active proxy and excluding embedded credentials).
pub fn is_connectable_relay_url(url: &str) -> bool {
    if is_connectable_public_relay_url(url) {
        return true;
    }
    if crate::services::admission_policy::is_configured_local_relay(url)
        && let Ok(parsed) = nostr::types::url::RelayUrl::parse(url)
        && let Ok(std_url) = url::Url::parse(url)
        && std_url.username().is_empty()
        && std_url.password().is_none()
    {
        if parsed
            .domain()
            .is_some_and(crate::platform::http::is_onion_host)
        {
            return crate::stores::nostr_client::is_native_proxy_configured();
        }
        return true;
    }
    false
}

fn record_user_relay_entry(pubkey: &str, entry: UserRelayEntry) {
    if entry.is_empty() {
        return;
    }
    if let Some(existing) = RELAY_COVERAGE.peek().user_relays.get(pubkey) {
        // Reject older NIP-65 events AND undated fallback hints (`created_at == 0`)
        // whenever a newer timestamped NIP-65 entry is already recorded.
        if existing.created_at > entry.created_at {
            return;
        }
        if *existing == entry {
            return;
        }
    }
    let mut coverage = RELAY_COVERAGE.write_unchecked();
    evict_if_at_cap(&mut coverage.user_relays, pubkey);
    coverage.user_relays.insert(pubkey.to_string(), entry);
}

/// Record unmarked relay URLs for a pubkey (e.g. from nprofile hints).
#[cfg(any(test, feature = "test-support"))]
pub fn record_user_relays(pubkey: &str, relay_urls: &[String]) {
    if relay_urls.is_empty() {
        return;
    }
    // Filter unconnectable URLs (onion / non-TLS) before they enter the
    // coverage map — see `is_connectable_relay_url`.
    let connectable: Vec<String> = relay_urls
        .iter()
        .filter(|url| is_connectable_relay_url(url))
        .cloned()
        .collect();
    if connectable.is_empty() {
        return;
    }
    record_user_relay_entry(pubkey, UserRelayEntry::from_unmarked_urls(connectable));
}

/// Get relay URLs for a pubkey ONLY if we have actual NIP-65 data for them.
/// Returns None if no specific relay data exists (no fallback to generic relays).
/// Use this to decide whether to generate nprofile vs npub.
pub fn get_known_user_relays(pubkey: &str) -> Option<Vec<String>> {
    let coverage = RELAY_COVERAGE.peek();
    coverage.user_relays.get(pubkey).and_then(|entry| {
        let urls = entry.all_urls();
        if urls.is_empty() {
            None
        } else {
            Some(urls)
        }
    })
}

/// Return known NIP-65 inbox (read) relays for `pubkey` (falling back to any
/// recorded relays for `pubkey`), without pulling in current-user defaults.
pub fn get_known_inbox_relays_for_pubkey(pubkey: &str) -> Vec<String> {
    let coverage = RELAY_COVERAGE.peek();
    if let Some(entry) = coverage.user_relays.get(pubkey) {
        let inbox = entry.for_purpose(RelayPurpose::Read);
        if !inbox.is_empty() {
            return inbox;
        }
        return entry.all_urls();
    }
    Vec::new()
}

/// Get the best relay URLs for fetching a given user's events (write/outbox relays),
/// merging any supplementary hints (`nprofile` / `p`-tag hints) behind NIP-65 relays.
/// Falls back to the current user's own read relays, then defaults.
pub fn get_relays_for_pubkey(pubkey: &str) -> Vec<String> {
    let base = {
        let coverage = RELAY_COVERAGE.peek();
        if let Some(entry) = coverage.user_relays.get(pubkey) {
            let outbox = entry.for_purpose(RelayPurpose::Write);
            if !outbox.is_empty() {
                Some(outbox)
            } else {
                let all = entry.all_urls();
                if !all.is_empty() {
                    Some(all)
                } else {
                    None
                }
            }
        } else {
            None
        }
    };
    if let Some(urls) = base {
        return append_supplementary_hints(pubkey, urls);
    }

    let metadata = USER_RELAY_METADATA.peek();
    let fallback = match metadata.as_ref() {
        Some(m) => m
            .relays
            .iter()
            .filter(|r| r.read)
            .map(|r| r.url.clone())
            .collect(),
        None => DEFAULT_NIP65_RELAYS
            .iter()
            .map(|s| s.to_string())
            .collect(),
    };
    append_supplementary_hints(pubkey, fallback)
}

/// Rank relay URLs by followed-author coverage from the live
/// [`RELAY_COVERAGE`] signal. See
/// [`RelayCoverageMap::top_relays_by_author_coverage`].
pub fn top_relays_by_author_coverage(authors: &[PublicKey], limit: usize) -> Vec<String> {
    RELAY_COVERAGE
        .peek()
        .top_relays_by_author_coverage(authors, limit)
}

/// Compute a two-pass greedy set-cover outbox plan from the live
/// [`RELAY_COVERAGE`] map. See [`RelayCoverageMap::compute_outbox_plan`].
pub fn compute_outbox_plan(
    authors: &[PublicKey],
    relays_per_author: usize,
    max_relays: usize,
) -> Vec<(RelayUrl, Vec<PublicKey>)> {
    RELAY_COVERAGE
        .peek()
        .compute_outbox_plan(authors, relays_per_author, max_relays)
}

/// Clear the coverage map and reactive follow outbox plan (called by
/// `stores::account_reset::reset_account_signals`).
pub fn clear_coverage() {
    let mut coverage = RELAY_COVERAGE.write();
    coverage.user_relays.clear();
    coverage.provenance.clear();
    coverage.hints.clear();
    *FOLLOW_OUTBOX_PLAN.write() = FollowOutboxPlan::default();
}

/// Compute and connect the reactive follow outbox plan for `authors`, adding
/// any newly needed outbox relays strictly with `RelayCapabilities::GOSSIP`
/// (never promoting them to `READ | WRITE`), recording their purpose as
/// `Outbox`, updating `FOLLOW_OUTBOX_PLAN`, and returning the plan filtered to
/// relays present in the pool.
pub async fn plan_and_connect_follow_outbox(
    client: &Client,
    authors: &[PublicKey],
) -> FollowOutboxPlan {
    plan_and_connect_outbox_relays(client, authors, true).await
}

/// Compute and connect a bounded outbox relay plan for an arbitrary `authors`
/// set. Pass `update_global_plan = true` only for the primary signed-in
/// following feed so ad-hoc queries (people lists, author profiles, streaming)
/// never clobber `FOLLOW_OUTBOX_PLAN`.
pub async fn plan_and_connect_outbox_relays(
    client: &Client,
    authors: &[PublicKey],
    update_global_plan: bool,
) -> FollowOutboxPlan {
    if authors.is_empty() {
        return FollowOutboxPlan::default();
    }
    let read_relays_map = client
        .relays()
        .with_capabilities(nostr_sdk::relay::RelayCapabilities::READ)
        .await;
    let connected_read_relays: Vec<RelayUrl> = read_relays_map
        .iter()
        .filter(|(_, r)| r.status().is_connected())
        .map(|(u, _)| u.clone())
        .collect();
    let fallback_read_relays: Vec<RelayUrl> = if !connected_read_relays.is_empty() {
        connected_read_relays.clone()
    } else {
        read_relays_map.into_keys().collect()
    };
    let blocked: std::collections::HashSet<String> = crate::stores::relay::nip65::BLOCKED_RELAYS
        .peek()
        .iter()
        .cloned()
        .collect();
    let e2e = crate::stores::relay::e2e_override::active_e2e_relay()
        .and_then(|u| RelayUrl::parse(&u).ok());

    let mut plan = {
        let coverage = RELAY_COVERAGE.peek();
        coverage.compute_follow_outbox_plan(
            authors,
            &connected_read_relays,
            &blocked,
            e2e.as_ref(),
            2,
            FOLLOW_OUTBOX_MAX_RELAYS,
        )
    };

    // Ensure every planned non-READ relay is added with `GOSSIP` only and
    // wake/connect newly-added or disconnected relays in parallel (bounded at
    // 1.2s total) so targeted fetches/subscriptions don't fire before the
    // WebSocket handshake completes.
    let existing = client.relays().all().await;
    let mut active_map: std::collections::BTreeMap<RelayUrl, std::collections::BTreeSet<PublicKey>> =
        std::collections::BTreeMap::new();
    let mut to_connect: Vec<RelayUrl> = Vec::new();
    let mut failed_authors: std::collections::BTreeSet<PublicKey> =
        plan.uncovered_authors.iter().copied().collect();

    for (url, assigned) in plan.relay_authors {
        if let Some(relay) = existing.get(&url) {
            if !relay.status().is_connected() {
                to_connect.push(url.clone());
            }
            active_map.entry(url).or_default().extend(assigned);
            continue;
        }
        crate::services::admission_policy::record_relay_purpose(
            url.as_str(),
            crate::services::admission_policy::AuthRelayPurpose::Outbox,
        );
        match client
            .add_relay(url.clone())
            .capabilities(nostr_sdk::relay::RelayCapabilities::GOSSIP)
            .await
        {
            Ok(_) => {
                to_connect.push(url.clone());
                active_map.entry(url).or_default().extend(assigned);
            }
            Err(e) => {
                log::debug!("Outbox planner: skipping relay {url}: {e}");
                failed_authors.extend(assigned);
            }
        }
    }

    // Any author whose planned outbox relay failed `add_relay` (or who had no
    // connected READ relays during Pass 3) is folded onto available READ relays
    // if no other active relay already covers them.
    if !failed_authors.is_empty() && !fallback_read_relays.is_empty() {
        let covered_elsewhere: std::collections::HashSet<PublicKey> = active_map
            .values()
            .flat_map(|set| set.iter().copied())
            .collect();
        let still_uncovered: Vec<PublicKey> = failed_authors
            .into_iter()
            .filter(|pk| !covered_elsewhere.contains(pk))
            .collect();
        if !still_uncovered.is_empty() {
            for read_url in &fallback_read_relays {
                if existing.get(read_url).is_some_and(|r| !r.status().is_connected())
                    && !to_connect.contains(read_url)
                {
                    to_connect.push(read_url.clone());
                }
                active_map
                    .entry(read_url.clone())
                    .or_default()
                    .extend(still_uncovered.iter().copied());
            }
        }
    }

    if !to_connect.is_empty() {
        futures::future::join_all(to_connect.into_iter().map(|url| async move {
            let _ = client
                .try_connect_relay(url, std::time::Duration::from_millis(1_200))
                .await;
        }))
        .await;
    }

    plan.relay_authors = active_map
        .into_iter()
        .filter(|(_, set)| !set.is_empty())
        .map(|(url, set)| (url, set.into_iter().collect()))
        .collect();
    if update_global_plan {
        let next_ver = FOLLOW_OUTBOX_PLAN.peek().version.wrapping_add(1);
        plan.version = next_ver;
        if dioxus::core::Runtime::try_current().is_some() {
            *FOLLOW_OUTBOX_PLAN.write() = plan.clone();
        }
    }
    plan
}

/// Number of users tracked in the coverage map.
#[cfg(any(test, feature = "test-support"))]
pub fn coverage_size() -> usize {
    RELAY_COVERAGE.peek().user_relays.len()
}

/// All relay URLs known to the coverage map (user NIP-65 lists, event
/// provenance, and relay hints), deduplicated. Used for autocomplete
/// suggestion sourcing.
pub fn known_coverage_urls() -> Vec<String> {
    let coverage = RELAY_COVERAGE.peek();
    let mut seen = std::collections::HashSet::new();
    let mut urls = Vec::new();
    for entry in coverage.user_relays.values() {
        for url in entry.read.iter().chain(entry.write.iter()) {
            if seen.insert(url.clone()) {
                urls.push(url.clone());
            }
        }
    }
    for list in coverage
        .provenance
        .values()
        .chain(coverage.hints.values())
    {
        for url in list {
            if seen.insert(url.clone()) {
                urls.push(url.clone());
            }
        }
    }
    urls
}

/// Record event provenance: which relay delivered an event by this author.
pub fn record_provenance(pubkey: &str, relay_url: &str) {
    let canon = canonical_relay_url(relay_url);
    if RELAY_COVERAGE
        .peek()
        .provenance
        .get(pubkey)
        .is_some_and(|list| list.iter().any(|u| u == &canon))
    {
        return;
    }
    let mut coverage = RELAY_COVERAGE.write_unchecked();
    evict_if_at_cap(&mut coverage.provenance, pubkey);
    let entry = coverage.provenance.entry(pubkey.to_string()).or_default();
    if !entry.iter().any(|u| u == &canon) {
        entry.push(canon);
        if entry.len() > 5 {
            entry.remove(0);
        }
    }
}

/// Record multiple supplementary relay hints (e.g. from `nprofile1…` or
/// `nevent1…` TLVs) into the hint tier so they merge with NIP-65 kind-`10002`
/// relays rather than shadowing Tier-1 `user_relays`.
pub fn record_relay_hints(pubkey: &str, relay_urls: &[String]) {
    for url in relay_urls {
        record_relay_hint(pubkey, url);
    }
}

/// Record a relay hint from a p-tag (index 2) or NIP-19 TLV for a pubkey.
pub fn record_relay_hint(pubkey: &str, relay_url: &str) {
    let url = relay_url.trim();
    if !url.starts_with("wss://") && !url.starts_with("ws://") {
        return;
    }
    let url = canonical_relay_url(&crate::utils::relay::upgrade_to_secure_relay_url(url));
    // Reject non-public/SSRF, clearnet ws://, and unproxied .onion relay hints
    // (never allowlisting LOCAL_RELAYS for untrusted external event/TLV hints).
    if !is_connectable_public_relay_url(&url) {
        return;
    }
    if RELAY_COVERAGE
        .peek()
        .hints
        .get(pubkey)
        .is_some_and(|list| list.iter().any(|u| u == &url))
    {
        return;
    }
    let mut coverage = RELAY_COVERAGE.write_unchecked();
    evict_if_at_cap(&mut coverage.hints, pubkey);
    let entry = coverage.hints.entry(pubkey.to_string()).or_default();
    if !entry.contains(&url) {
        entry.push(url);
        if entry.len() > 5 {
            entry.remove(0);
        }
    }
}

/// Record a kind 10002 event into the coverage map (eager population).
pub fn record_relay_list_from_event(event: &nostr::event::Event) {
    if event.kind != Kind::RelayList {
        return;
    }
    let relays = parse_relay_list_event(event);
    let entry = UserRelayEntry::from_configs_with_ts(&relays, event.created_at.as_secs());
    if !entry.is_empty() {
        record_user_relay_entry(&event.pubkey.to_hex(), entry);
    }
}

/// Record relay list from a RelaysMap (e.g., from batch DB query) into the coverage map.
pub fn record_relay_list_from_event_by_map(
    pk: &PublicKey,
    relays_map: &std::collections::HashMap<RelayUrl, Option<RelayMetadata>>,
) {
    let entry = UserRelayEntry::from_relays_map(relays_map);
    if !entry.is_empty() {
        record_user_relay_entry(&pk.to_hex(), entry);
    }
}

/// Extract and record relay hints from p-tags in an event.
fn extract_and_record_hints(event: &nostr::event::Event) {
    for tag in event.tags.iter() {
        let slice = tag.as_slice();
        if slice.first().map(|s| s.as_str()) == Some("p") && slice.len() >= 3
            && let Some(url) = slice.get(2) {
                let url_str = url.as_str();
                if url_str.starts_with("wss://") || url_str.starts_with("ws://") {
                    let pk = slice[1].as_str();
                    record_relay_hint(pk, url_str);
                }
            }
    }
}

/// Result of connecting to relays temporarily for a targeted fetch.
///
/// Separates pre-existing connected relays from newly-added ones so that
/// cleanup only removes relays we actually added, avoiding disconnecting
/// the user's own persistent relays.
#[derive(Clone, Debug, Default)]
pub struct EphemeralResult {
    /// All connected URLs (pre-existing + newly added) — use for querying.
    pub connected: Vec<String>,
    /// Only the URLs we added to the pool — use for cleanup.
    pub newly_added: Vec<String>,
}

/// Connect to relays temporarily for a targeted fetch.
///
/// Two-phase batch approach to avoid pool RwLock contention:
/// - Phase A: Batch `add_relay` for all URLs (write locks, ~1ms each)
/// - Phase B: Parallel `try_connect_relay` with bounded concurrency (read locks coexist)
///
/// Uses `reconnect(false)` so failed connections are not auto-retried.
/// Returns an `EphemeralResult` distinguishing pre-existing relays from newly-added ones.
///
/// **Concurrent dedup**: if another caller has already added/connecting a URL
/// (tracked in `EPHEMERAL_IN_USE`), it is treated as "already connected" and
/// excluded from `newly_added`. This prevents two concurrent callers (e.g. the
/// profile metadata fetch and the profile tab-events stream) from each tracking
/// the same relay for cleanup and then racing to remove it while the other is
/// still using it.
/// Cancellation guard created before any `.await` inside
/// [`connect_ephemeral_relays`]. If the connecting future is dropped mid-flight,
/// this guard atomically signals any waiting concurrent callers (`Failed`),
/// releases refcounts, and removes newly-added relays so neither `EPHEMERAL_STATE`
/// nor the client pool can ever leak.
struct InFlightConnectGuard {
    client: Client,
    /// Relays this call is leading: `(url_str, normalized, added_to_pool)`.
    leading: Vec<(String, String, bool)>,
    /// Relays where this call holds a settled refcount in `in_use`: `(url_str, normalized)`.
    settled_claims: Vec<(String, String)>,
    /// Relays where this call registered as a waiter on another leader's in-flight connect.
    waiting: Vec<(
        String,
        String,
        u64,
        tokio::sync::watch::Receiver<Option<EphemeralConnectOutcome>>,
    )>,
    armed: bool,
}

/// Release a coalesced ephemeral waiter on cancellation or timeout (`W3-P1-05`).
///
/// Mirrors `InFlightConnectGuard::drop`:
/// - If the leader is still connecting for `attempt_id`, decrement `entry.waiters`.
/// - Otherwise, if the leader already settled with `ConnectedEphemeral` (and
///   pre-credited `1 + waiters` in `state.in_use`), decrement `state.in_use` and
///   record `url_str` in `to_force_remove` when the refcount reaches `0`.
fn release_ephemeral_waiter(
    state: &mut EphemeralState,
    url_str: String,
    normalized: &str,
    attempt_id: u64,
    rx: &tokio::sync::watch::Receiver<Option<EphemeralConnectOutcome>>,
    to_force_remove: &mut Vec<String>,
) {
    if let Some(entry) = state.connecting.get_mut(normalized)
        && entry.attempt_id == attempt_id
    {
        entry.waiters = entry.waiters.saturating_sub(1);
    } else if *rx.borrow() == Some(EphemeralConnectOutcome::ConnectedEphemeral) {
        match state.in_use.get_mut(normalized) {
            Some(count) if *count > 1 => {
                *count -= 1;
            }
            Some(_) => {
                state.in_use.remove(normalized);
                to_force_remove.push(url_str);
            }
            None => {}
        }
    }
}

impl Drop for InFlightConnectGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let mut to_force_remove: Vec<String> = Vec::new();
        {
            let mut state = lock_ephemeral_state();
            for (url_str, normalized, added_to_pool) in self.leading.drain(..) {
                if let Some(entry) = state.connecting.remove(&normalized) {
                    let _ = entry.tx.send(Some(EphemeralConnectOutcome::Failed));
                }
                if added_to_pool {
                    to_force_remove.push(url_str);
                }
            }
            for (url_str, normalized) in self.settled_claims.drain(..) {
                match state.in_use.get_mut(&normalized) {
                    Some(count) if *count > 1 => {
                        *count -= 1;
                    }
                    Some(_) => {
                        state.in_use.remove(&normalized);
                        to_force_remove.push(url_str);
                    }
                    None => {}
                }
            }
            for (url_str, normalized, attempt_id, rx) in self.waiting.drain(..) {
                release_ephemeral_waiter(
                    &mut state,
                    url_str,
                    &normalized,
                    attempt_id,
                    &rx,
                    &mut to_force_remove,
                );
            }
        }
        if !to_force_remove.is_empty() && !std::thread::panicking() {
            let client = self.client.clone();
            crate::platform::spawn::spawn_cleanup_catch_unwind(
                "ephemeral_connect_cancel",
                async move {
                    for url in to_force_remove {
                        let _ = client.remove_relay(url.as_str()).force().await;
                    }
                },
            );
        }
    }
}

pub fn connect_ephemeral_relays(
    client: &Client,
    urls: &[String],
) -> impl std::future::Future<Output = EphemeralResult> + 'static {
    connect_ephemeral_relays_owned(client.clone(), urls.to_vec())
}

async fn connect_ephemeral_relays_owned(client: Client, urls: Vec<String>) -> EphemeralResult {
    use futures::stream::{self, StreamExt};

    // Every pool member, whatever its capabilities: membership is what
    // matters here (a member must never be claimed and later force-removed),
    // and the default READ|WRITE snapshot hides GOSSIP-only members.
    let relays = client.relays().all().await;
    let members_map: std::collections::HashMap<String, nostr_sdk::relay::Relay> = relays
        .into_iter()
        .map(|(u, r)| (crate::utils::relay::normalize_known_relay_url(u.as_str()), r))
        .collect();
    let mut already_connected: Vec<String> = Vec::new();
    let mut pre_existing_to_wake: Vec<(String, nostr_sdk::relay::Relay)> = Vec::new();
    let mut settled_claims: Vec<(String, String)> = Vec::new();
    let mut awaiting_in_flight: Vec<(
        String,
        String,
        u64,
        tokio::sync::watch::Receiver<Option<EphemeralConnectOutcome>>,
    )> = Vec::new();
    let mut to_add: Vec<(nostr::types::url::Url, String)> = Vec::new();
    let mut seen_in_call: std::collections::HashSet<String> = std::collections::HashSet::new();

    // Atomic check-and-claim:
    // - If another caller is mid-connect (`connecting`), subscribe and await its
    //   result rather than returning an unconnected relay as `already_connected`.
    // - If another caller already holds a settled ephemeral claim (`in_use`),
    //   bump its refcount and include it in `newly_added` for cleanup.
    // - Pre-existing persistent pool members (`members_map` and neither `in_use` nor
    //   `connecting`) are checked for live connectivity; sleeping/disconnected
    //   members are woken before being returned in `connected` and never evicted.
    {
        let mut state = lock_ephemeral_state();
        for raw_url in &urls {
            let url = crate::utils::relay::upgrade_to_secure_relay_url(raw_url);
            if !is_connectable_public_relay_url(&url) {
                continue;
            }
            let Ok(parsed) = nostr::types::url::Url::parse(&url) else {
                continue;
            };
            let normalized = crate::utils::relay::normalize_known_relay_url(&url);
            if !seen_in_call.insert(normalized.clone()) {
                continue;
            }
            if let Some(entry) = state.connecting.get_mut(&normalized) {
                entry.waiters = entry.waiters.saturating_add(1);
                let rx = entry.tx.subscribe();
                let attempt_id = entry.attempt_id;
                awaiting_in_flight.push((url, normalized, attempt_id, rx));
            } else if let Some(count) = state.in_use.get_mut(&normalized) {
                *count = count.saturating_add(1);
                if let Some(relay) = members_map.get(&normalized)
                    && !relay.status().is_connected()
                {
                    pre_existing_to_wake.push((url.clone(), relay.clone()));
                } else {
                    already_connected.push(url.clone());
                }
                settled_claims.push((url, normalized));
            } else if let Some(relay) = members_map.get(&normalized) {
                if relay.status().is_connected() {
                    already_connected.push(url);
                } else {
                    pre_existing_to_wake.push((url, relay.clone()));
                }
            } else {
                state.next_attempt_id = state.next_attempt_id.wrapping_add(1);
                let attempt_id = state.next_attempt_id;
                let (tx, _rx) = tokio::sync::watch::channel(None);
                state.connecting.insert(
                    normalized.clone(),
                    EphemeralConnectingEntry {
                        attempt_id,
                        tx,
                        waiters: 0,
                    },
                );
                to_add.push((parsed, normalized));
            }
        }
    } // lock released — before any .await

    // Arm cancellation guard IMMEDIATELY after releasing `EPHEMERAL_STATE` and
    // BEFORE ANY `.await` (including waking pre-existing relays) so mid-connect
    // cancellation never leaks refcounts, pool slots, or hung concurrent waiters.
    let mut guard = InFlightConnectGuard {
        client: client.clone(),
        leading: to_add
            .iter()
            .map(|(u, norm)| (u.to_string(), norm.clone(), false))
            .collect(),
        settled_claims: settled_claims.clone(),
        waiting: awaiting_in_flight
            .iter()
            .map(|(u, norm, aid, rx)| (u.clone(), norm.clone(), *aid, rx.clone()))
            .collect(),
        armed: true,
    };

    // Wake sleeping/disconnected pre-existing pool members before claiming them
    // as connected. Note SDK 0.45.4 `try_connect_relay` returns Ok(()) immediately
    // for Pending/Connecting/Disconnected (`can_connect() == false`), so those
    // statuses must await `relay.wait_for_connection(...)`.
    if !pre_existing_to_wake.is_empty() {
        let wake_futs = pre_existing_to_wake.into_iter().map(|(url, relay)| {
            let client = client.clone();
            async move {
                use nostr_sdk::relay::RelayStatus;
                let timeout = Duration::from_secs(3);
                match relay.status() {
                    RelayStatus::Connected => return Some(url),
                    RelayStatus::Initialized | RelayStatus::Terminated | RelayStatus::Sleeping => {
                        let _ = client.try_connect_relay(relay.url().clone(), timeout).await;
                    }
                    RelayStatus::Pending | RelayStatus::Connecting | RelayStatus::Disconnected => {
                        relay.wait_for_connection(timeout).await;
                    }
                    RelayStatus::Banned | RelayStatus::Shutdown => return None,
                }
                if relay.status().is_connected() {
                    Some(url)
                } else {
                    None
                }
            }
        });
        for url in futures::future::join_all(wake_futs).await.into_iter().flatten() {
            already_connected.push(url);
        }
    }

    let mut newly_added_owned: Vec<String> =
        settled_claims.into_iter().map(|(u, _)| u).collect();
    let mut connected_leading: Vec<String> = Vec::new();

    if !to_add.is_empty() {
        // `Ok(true)` means this call added the relay; `Ok(false)` means it was
        // already a member. Only relays this call added may be force-removed
        // again — a pre-existing member's connection failure is its own business.
        // Use granular AddRelay builder methods (never `.opts(...)`) so the client's
        // configured native SOCKS5/Tor proxy is preserved.
        let urls_to_connect: Vec<nostr::types::url::Url> =
            to_add.into_iter().map(|(u, _)| u).collect();
        for (idx, url) in urls_to_connect.iter().cloned().enumerate() {
            let added = matches!(
                client
                    .add_relay(url.as_str())
                    .capabilities(RelayCapabilities::GOSSIP)
                    .reconnect(false)
                    .sleep_when_idle(SleepWhenIdle::Enabled {
                        timeout: Duration::from_secs(300),
                    })
                    .await,
                Ok(true)
            );
            guard.leading[idx].2 = added;
        }

        const MAX_CONCURRENT: usize = 5;
        let newly_connected: Vec<String> = stream::iter(urls_to_connect)
            .map(|url| {
                let client = client.clone();
                async move {
                    if client
                        .try_connect_relay(url.as_str(), Duration::from_secs(3))
                        .await
                        .is_ok()
                    {
                        Some(url.to_string())
                    } else {
                        None
                    }
                }
            })
            .buffer_unordered(MAX_CONCURRENT)
            .filter_map(|r| async { r })
            .collect()
            .await;

        let newly_set: std::collections::HashSet<String> = newly_connected.into_iter().collect();
        let mut force_remove_failed: Vec<String> = Vec::new();
        {
            let mut state = lock_ephemeral_state();
            for (url_str, normalized, we_added) in guard.leading.drain(..) {
                let did_connect = newly_set.contains(&url_str);
                let connecting_entry = state.connecting.remove(&normalized);
                let waiters = connecting_entry.as_ref().map(|e| e.waiters).unwrap_or(0);
                let outcome = if did_connect && we_added {
                    let entry = state.in_use.entry(normalized.clone()).or_insert(0);
                    *entry = entry.saturating_add(1 + waiters);
                    guard.settled_claims.push((url_str.clone(), normalized));
                    newly_added_owned.push(url_str.clone());
                    connected_leading.push(url_str);
                    EphemeralConnectOutcome::ConnectedEphemeral
                } else if did_connect {
                    connected_leading.push(url_str);
                    EphemeralConnectOutcome::ConnectedPreExisting
                } else {
                    if we_added {
                        force_remove_failed.push(url_str);
                    } else {
                        log::debug!(
                            "connect_ephemeral_relays: {url_str} is a pre-existing member; left in the pool"
                        );
                    }
                    EphemeralConnectOutcome::Failed
                };
                if let Some(entry) = connecting_entry {
                    let _ = entry.tx.send(Some(outcome));
                }
            }
        }
        for url in force_remove_failed {
            let _ = client.remove_relay(url.as_str()).force().await;
        }
    }

    if !awaiting_in_flight.is_empty() {
        // Bound waiter coalescing with a safety timeout so a stalled or aborted
        // leader can never hang concurrent callers indefinitely.
        const IN_FLIGHT_WAITER_TIMEOUT_MS: u32 = 15_000;
        let waiter_futures = awaiting_in_flight
            .into_iter()
            .map(|(url, normalized, attempt_id, mut rx)| async move {
                let outcome = match crate::platform::future::with_timeout_ms(
                    rx.wait_for(|v| v.is_some()),
                    IN_FLIGHT_WAITER_TIMEOUT_MS,
                )
                .await
                {
                    Ok(Ok(val)) => *val,
                    Ok(Err(_)) | Err(_) => None,
                };
                (url, normalized, attempt_id, outcome)
            });
        let waiter_results = futures::future::join_all(waiter_futures).await;
        let mut to_force_remove: Vec<String> = Vec::new();
        for (url, normalized, attempt_id, outcome) in waiter_results {
            let removed_rx = guard
                .waiting
                .iter()
                .position(|(_, n, aid, _)| n == &normalized && *aid == attempt_id)
                .map(|pos| guard.waiting.remove(pos).3);
            match outcome {
                Some(EphemeralConnectOutcome::ConnectedEphemeral) => {
                    guard.settled_claims.push((url.clone(), normalized));
                    already_connected.push(url.clone());
                    newly_added_owned.push(url);
                }
                Some(EphemeralConnectOutcome::ConnectedPreExisting) => {
                    already_connected.push(url);
                }
                Some(EphemeralConnectOutcome::Failed) => {}
                None => {
                    if let Some(rx) = removed_rx {
                        let mut state = lock_ephemeral_state();
                        release_ephemeral_waiter(
                            &mut state,
                            url,
                            &normalized,
                            attempt_id,
                            &rx,
                            &mut to_force_remove,
                        );
                    }
                }
            }
        }
        for url in to_force_remove {
            let _ = client.remove_relay(url.as_str()).force().await;
        }
    }

    guard.armed = false;

    let mut connected = already_connected;
    connected.extend(connected_leading);
    EphemeralResult {
        connected,
        newly_added: newly_added_owned,
    }
}

static EPHEMERAL_WRITE_GRANTS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<(u64, String), usize>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Synchronous-Drop RAII guard granting temporary `RelayCapabilities::GOSSIP`
/// write permission on pre-existing `READ`-only or `DISCOVERY`-only pool relays
/// during targeted `send_event().to(...)` calls.
///
/// Keyed by `(client_generation, normalized_url)` so overlapping writes across
/// a `rebuild_client()` boundary never suppress adding `GOSSIP` on the new
/// client's `Relay` handle or strip it when the old client's grant drops.
#[derive(Default)]
pub struct TemporaryWriteGrant {
    grants: Vec<(u64, String, nostr_sdk::relay::Relay)>,
}

impl Drop for TemporaryWriteGrant {
    fn drop(&mut self) {
        if self.grants.is_empty() {
            return;
        }
        let mut map = EPHEMERAL_WRITE_GRANTS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        for (client_gen, normalized, relay) in self.grants.drain(..) {
            let key = (client_gen, normalized);
            match map.get_mut(&key) {
                Some(count) if *count > 1 => {
                    *count -= 1;
                }
                Some(_) => {
                    map.remove(&key);
                    relay
                        .capabilities()
                        .remove(nostr_sdk::relay::RelayCapabilities::GOSSIP);
                }
                None => {}
            }
        }
    }
}

/// Acquire refcounted temporary `GOSSIP` write grants on any pool member in
/// `urls` that currently lacks `can_write()` (e.g. `READ`-only or `DISCOVERY`-only
/// indexers) or already holds an active temporary write grant for the active
/// `client_generation`.
pub async fn acquire_temporary_write_grants(
    client: &Client,
    urls: &[String],
) -> TemporaryWriteGrant {
    let client_gen = crate::stores::nostr_client::client_generation();
    acquire_temporary_write_grants_for_gen(client, urls, client_gen).await
}

async fn acquire_temporary_write_grants_for_gen(
    client: &Client,
    urls: &[String],
    client_gen: u64,
) -> TemporaryWriteGrant {
    let mut grants = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in urls {
        let normalized = crate::utils::relay::normalize_known_relay_url(raw);
        if !seen.insert(normalized.clone()) {
            continue;
        }
        let Ok(parsed) = nostr::types::url::RelayUrl::parse(raw) else {
            continue;
        };
        let Ok(Some(relay)) = client.relay(parsed).await else {
            continue;
        };
        let mut map = EPHEMERAL_WRITE_GRANTS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Bound map growth if an old generation's grant was ever forgotten.
        map.retain(|(g, _), _| client_gen.saturating_sub(*g) <= 8);
        let key = (client_gen, normalized.clone());
        if let Some(count) = map.get_mut(&key) {
            *count = count.saturating_add(1);
            grants.push((client_gen, normalized, relay));
        } else if !relay.capabilities().load().can_write() {
            relay
                .capabilities()
                .add(nostr_sdk::relay::RelayCapabilities::GOSSIP);
            map.insert(key, 1);
            grants.push((client_gen, normalized, relay));
        }
    }
    TemporaryWriteGrant { grants }
}

/// RAII guard for ephemeral relays connected via [`connect_ephemeral_relays_guarded`]
/// or [`connect_ephemeral_relays_for_write_guarded`].
/// Dropping the guard without calling [`cleanup`](Self::cleanup) automatically
/// releases temporary write grants synchronously and schedules ephemeral pool
/// cleanup safely so cancelled futures never leak pool slots or refcounts.
pub struct EphemeralGuard {
    client: Client,
    pub connected: Vec<String>,
    newly_added: Vec<String>,
    _write_grants: TemporaryWriteGrant,
}

impl EphemeralGuard {
    pub async fn cleanup(mut self) {
        let to_clean = std::mem::take(&mut self.newly_added);
        // Drop write grants before removing newly_added relays.
        self._write_grants = TemporaryWriteGrant::default();
        if !to_clean.is_empty() {
            cleanup_ephemeral_relays(&self.client, &to_clean).await;
        }
    }
}

impl Drop for EphemeralGuard {
    fn drop(&mut self) {
        if self.newly_added.is_empty() || std::thread::panicking() {
            return;
        }
        let client = self.client.clone();
        let to_clean = std::mem::take(&mut self.newly_added);
        crate::platform::spawn::spawn_cleanup_catch_unwind("ephemeral_guard_drop", async move {
            cleanup_ephemeral_relays(&client, &to_clean).await;
        });
    }
}

/// Connect ephemeral relays and return an RAII [`EphemeralGuard`] ensuring
/// refcounts and pool slots are always released on completion, error, or cancel.
pub fn connect_ephemeral_relays_guarded(
    client: &Client,
    urls: &[String],
) -> impl std::future::Future<Output = EphemeralGuard> + 'static {
    for u in urls {
        crate::services::admission_policy::record_relay_purpose(
            u,
            crate::services::admission_policy::AuthRelayPurpose::Ephemeral,
        );
    }
    let client = client.clone();
    let urls = urls.to_vec();
    async move {
        let eph = connect_ephemeral_relays_owned(client.clone(), urls).await;
        EphemeralGuard {
            client,
            connected: eph.connected,
            newly_added: eph.newly_added,
            _write_grants: TemporaryWriteGrant::default(),
        }
    }
}

/// Connect ephemeral relays for a targeted write (`send_event().to(...)`) and
/// grant refcounted temporary `GOSSIP` write permission on any pre-existing
/// `READ`-only or `DISCOVERY`-only pool relay in `connected`.
pub async fn connect_ephemeral_relays_for_write_guarded(
    client: &Client,
    urls: &[String],
) -> EphemeralGuard {
    for u in urls {
        crate::services::admission_policy::record_relay_purpose(
            u,
            crate::services::admission_policy::AuthRelayPurpose::Ephemeral,
        );
    }
    let eph = connect_ephemeral_relays(client, urls).await;
    let write_grants = acquire_temporary_write_grants(client, &eph.connected).await;
    EphemeralGuard {
        client: client.clone(),
        connected: eph.connected,
        newly_added: eph.newly_added,
        _write_grants: write_grants,
    }
}

/// Filter candidate gossip relay URLs according to connectability policy:
/// - `allow_local == false`: strictly public relays (`is_connectable_public_relay_url`),
///   preventing untrusted remote lists (e.g. Marmot `0x8004`, DVM hints) from dialing
///   `LOCAL_RELAYS`, private/RFC1918/loopback hosts, embedded credentials, or `.onion`
///   without an active proxy.
/// - `allow_local == true`: allows explicitly user-configured `LOCAL_RELAYS` via
///   `is_connectable_relay_url` for user-owned outbox lists.
pub(crate) fn filter_connectable_gossip_relay_urls(
    urls: &[String],
    allow_local: bool,
) -> Vec<nostr::types::url::RelayUrl> {
    if let Some(e2e_url) = crate::stores::relay::e2e_override::active_e2e_relay() {
        return nostr::types::url::RelayUrl::parse(&e2e_url)
            .into_iter()
            .collect();
    }
    let mut parsed_urls: Vec<nostr::types::url::RelayUrl> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for raw in urls {
        let candidate = if allow_local
            && crate::services::admission_policy::is_configured_local_relay(raw.trim())
        {
            raw.trim().to_string()
        } else {
            crate::utils::relay::upgrade_to_secure_relay_url(raw)
        };
        let allowed = if allow_local {
            is_connectable_relay_url(&candidate)
        } else {
            is_connectable_public_relay_url(&candidate)
        };
        if !allowed {
            continue;
        }
        let Ok(url) = nostr::types::url::RelayUrl::parse(&candidate) else {
            continue;
        };
        if crate::stores::relay::is_relay_blocked(url.as_str()) {
            continue;
        }
        if seen.insert(url.clone()) {
            parsed_urls.push(url);
        }
    }
    parsed_urls
}

/// Ensure session-persistent `GOSSIP`-capability relays are present in the pool
/// and connected (used by untrusted remote relay lists such as Marmot MLS group
/// `0x8004` relays, DVM relays, etc.).
///
/// Enforces [`is_connectable_public_relay_url`] (never dialing `LOCAL_RELAYS`,
/// private/loopback hosts, embedded credentials, or `.onion` without proxy).
/// For user-owned outbox lists that should retain `LOCAL_RELAYS`, use
/// [`ensure_gossip_relays_connected_with_policy`] with `allow_local = true`.
pub async fn ensure_gossip_relays_connected(
    client: &Client,
    urls: &[String],
) -> Vec<nostr::types::url::RelayUrl> {
    ensure_gossip_relays_connected_with_policy(client, urls, false).await
}

/// Ensure session-persistent `GOSSIP`-capability relays are present in the pool
/// and connected with explicit local-relay policy control.
///
/// Honors `active_e2e_relay()`, filters invalid/blocked/unconnectable URLs,
/// adds missing relays with `RelayCapabilities::GOSSIP` + `reconnect(true)`
/// (never promoting to `READ | WRITE`), disambiguates `add_relay`'s `Ok(false)`
/// via `client.relay(...)`, wakes sleeping/disconnected pool members, and
/// returns only canonical pool-verified `RelayUrl`s.
pub async fn ensure_gossip_relays_connected_with_policy(
    client: &Client,
    urls: &[String],
    allow_local: bool,
) -> Vec<nostr::types::url::RelayUrl> {
    let parsed_urls = filter_connectable_gossip_relay_urls(urls, allow_local);
    if parsed_urls.is_empty() {
        return Vec::new();
    }
    let existing = client.relays().all().await;
    let mut to_connect = Vec::new();
    for url in &parsed_urls {
        if let Some(relay) = existing.get(url) {
            if !relay.status().is_connected() {
                to_connect.push((url.clone(), Some(relay.clone())));
            }
        } else {
            let add_res = client
                .add_relay(url.clone())
                .capabilities(nostr_sdk::relay::RelayCapabilities::GOSSIP)
                .reconnect(true)
                .await;
            match add_res {
                Ok(true) => {
                    to_connect.push((url.clone(), None));
                }
                Ok(false) => {
                    // `add_relay` returns `Ok(false)` both when `admit_relay`
                    // rejected the URL (absent from pool) and when another task
                    // inserted the relay concurrently (present in pool).
                    if let Ok(Some(relay)) = client.relay(url.clone()).await
                        && !relay.status().is_connected()
                    {
                        to_connect.push((url.clone(), Some(relay)));
                    }
                }
                Err(_) => {}
            }
        }
    }
    if !to_connect.is_empty() {
        let futs = to_connect.into_iter().map(|(url, maybe_relay)| {
            let client = client.clone();
            async move {
                use nostr_sdk::relay::RelayStatus;
                let timeout = Duration::from_secs(3);
                match maybe_relay {
                    Some(relay) => match relay.status() {
                        RelayStatus::Connected => {}
                        RelayStatus::Terminated => {
                            let _ = crate::stores::relay::connection::force_reconnect_relay(
                                &client,
                                &url,
                            )
                            .await;
                        }
                        RelayStatus::Initialized | RelayStatus::Sleeping => {
                            let _ = client.try_connect_relay(url, timeout).await;
                        }
                        RelayStatus::Pending
                        | RelayStatus::Connecting
                        | RelayStatus::Disconnected => {
                            relay.wait_for_connection(timeout).await;
                        }
                        RelayStatus::Banned | RelayStatus::Shutdown => {}
                    },
                    None => {
                        let _ = client.try_connect_relay(url, timeout).await;
                    }
                }
            }
        });
        futures::future::join_all(futs).await;
    }
    let current = client.relays().all().await;
    parsed_urls
        .into_iter()
        .filter(|u| current.contains_key(u))
        .collect()
}

/// Release one refcount per URL in `urls`, force-removing a relay from the pool
/// only when its last ephemeral claim drops to zero.
pub async fn cleanup_ephemeral_relays(client: &Client, urls: &[String]) {
    for url in urls {
        let normalized = crate::utils::relay::normalize_known_relay_url(url);
        let should_remove = {
            let mut state = lock_ephemeral_state();
            match state.in_use.get_mut(&normalized) {
                Some(count) if *count > 1 => {
                    *count -= 1;
                    false
                }
                Some(_) => {
                    state.in_use.remove(&normalized);
                    true
                }
                None => false,
            }
        };
        if should_remove {
            let _ = client.remove_relay(url.as_str()).force().await;
        }
    }
}

/// Check whether a relay URL is currently claimed or connecting via
/// `connect_ephemeral_relays` on the current client generation.
pub fn is_ephemeral_relay(url: &str) -> bool {
    let normalized = crate::utils::relay::normalize_known_relay_url(url);
    let state = lock_ephemeral_state();
    state.in_use.contains_key(&normalized) || state.connecting.contains_key(&normalized)
}

/// Whether a GOSSIP-only pool member is dormant and may be swept.
///
/// GOSSIP-only is the shape of every subscription-target relay (feed
/// authors' relays, marketplace relays, ephemeral fetch targets). A relay
/// that is connected or connecting is in use by a view and is kept — only
/// one that has gone dormant (sleeping after its idle timeout, never
/// connected, or dropped) is removed — and never while an ephemeral fetch or
/// an active Nest room still lists it.
fn is_dormant_gossip_relay(caps: RelayCapabilities, status: RelayStatus, in_use: bool) -> bool {
    let dormant = matches!(
        status,
        RelayStatus::Sleeping | RelayStatus::Initialized | RelayStatus::Disconnected | RelayStatus::Terminated
    );
    super::room_relays::is_gossip_only(&caps) && dormant && !in_use
}

/// Remove dormant gossip-only relays from the pool.
///
/// Preserves user-configured relays (which have READ/WRITE capabilities),
/// discovery relays (which have the DISCOVERY capability) and any GOSSIP-only
/// relay a view is still using (connected, or listed by an ephemeral fetch or
/// an active room/page view). Only a dormant relay with the GOSSIP capability
/// and no READ, WRITE, or DISCOVERY capability is removed.
///
/// Returns the number of relays removed.
pub async fn cleanup_gossip_relays(client: &Client) -> usize {
    let all = client.relays().all().await;
    // Relays a subscription or an active view (a nest room, a group page) is
    // still using are not dormant: removing them mid-use fails every targeted
    // call that snapshotted them.
    let active_views = super::room_relays::active_view_relay_urls();
    let mut removed = 0;
    for (url, relay) in all {
        let caps = relay.capabilities();
        let normalized = crate::utils::relay::normalize_known_relay_url(url.as_str());
        let in_use = is_ephemeral_relay(&normalized) || active_views.contains(&normalized);
        if is_dormant_gossip_relay(caps.load(), relay.status(), in_use) {
            let _ = client.remove_relay(url.as_str()).force().await;
            removed += 1;
        }
    }
    if removed > 0 {
        log::info!("Cleaned up {} dormant gossip-only relays", removed);
    }
    removed
}

/// Record event provenance, p-tag relay hints, and eager kind-10002 relay
/// lists for an event delivered by `relay_url`. Called on the Dioxus runtime
/// thread from `event_cache::drain_ingested_events` (fed by the single
/// `NotificationDispatcher` funnel, replacing the old separate notification
/// listener task).
pub fn ingest_event_provenance(event: &nostr::event::Event, relay_url: &str) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let pubkey_hex = event.pubkey.to_hex();
    record_provenance(&pubkey_hex, relay_url);
    extract_and_record_hints(event);
    if event.kind == Kind::RelayList {
        record_relay_list_from_event(event);
    }
}

/// Bulk prefetch relay lists for followed users at startup.
///
/// Queries the SDK database (instant) for all followed users' kind 10002 events,
/// then spawns a background task to fetch missing ones from the network.
pub async fn prefetch_relay_lists_for_follows() {
    // Attribution span: interleaves relay-list fetch awaits with
    // RELAY_COVERAGE writes (preload + network phases).
    let _span = crate::platform::perf::begin("coverage_preload");
    let pubkey_str = match crate::stores::auth_store::get_pubkey() {
        Some(pk) => pk,
        None => return,
    };
    let contacts = match nostr_client::fetch_contacts(pubkey_str).await {
        Ok(c) => c,
        Err(_) => return,
    };
    if contacts.is_empty() {
        return;
    }

    let pubkeys: Vec<PublicKey> = contacts
        .iter()
        .filter_map(|p| PublicKey::from_hex(p).ok())
        .collect();
    if pubkeys.is_empty() {
        return;
    }

    let client = match nostr_client::get_client() {
        Some(c) => c,
        None => return,
    };

    let filter = Filter::new().kind(Kind::RelayList).authors(pubkeys);
    if let Ok(events) = client.database().query(filter).await {
        // Kind 10002 is replaceable: keep only the newest list per author (NIP-01 tie-break)
        let mut newest: std::collections::HashMap<PublicKey, nostr::event::Event> =
            std::collections::HashMap::new();
        for event in events {
            match newest.entry(event.pubkey) {
                std::collections::hash_map::Entry::Occupied(mut occupied) => {
                    let cur = occupied.get();
                    if (event.created_at, std::cmp::Reverse(event.id))
                        > (cur.created_at, std::cmp::Reverse(cur.id))
                    {
                        occupied.insert(event);
                    }
                }
                std::collections::hash_map::Entry::Vacant(vacant) => {
                    vacant.insert(event);
                }
            }
        }
        let mut count = 0usize;
        {
            let mut coverage = RELAY_COVERAGE.write();
            for (pk, event) in &newest {
                let relays_map: std::collections::HashMap<RelayUrl, Option<RelayMetadata>> =
                    nostr::nips::nip65::extract_relay_list(event).collect();
                if !relays_map.is_empty() {
                    let entry = UserRelayEntry::from_relays_map_with_ts(
                        &relays_map,
                        event.created_at.as_secs(),
                    );
                    if !entry.is_empty() {
                        let pk_hex = pk.to_hex();
                        if coverage
                            .user_relays
                            .get(&pk_hex)
                            .is_some_and(|existing| existing.created_at > entry.created_at)
                        {
                            continue;
                        }
                        evict_if_at_cap(&mut coverage.user_relays, &pk_hex);
                        coverage.user_relays.insert(pk_hex, entry);
                        count += 1;
                    }
                }
            }
        }
        log::info!("Preloaded relay lists for {count} followed users from DB");

        let cached: std::collections::HashSet<String> =
            RELAY_COVERAGE.peek().user_relays.keys().cloned().collect();
        let missing: Vec<String> = contacts
            .into_iter()
            .filter(|p| !cached.contains(p))
            .collect();

        if !missing.is_empty() {
            log::info!(
                "Fetching relay lists from network for {} uncached follows (deferred, indexer-routed)",
                missing.len()
            );
            crate::platform::spawn::spawn_forever_catch_unwind("coverage_backfill", async move {
                let captured_client = client;
                // Defer the sweep off the boot window: follow coverage only
                // feeds deep-page outbox routing (the first page already
                // uses the user's own write relays), and this fetch used to
                // run beside the first-load stream + profile warmup, adding
                // up to 2 x 10s of background fetch+parse to the boot burst.
                crate::platform::timer::sleep_ms(5_000).await;
                // Re-resolve the client after the deferral (R2 review): a
                // login/logout rebuild inside this window (plausible at
                // first login, exactly when this sweep runs) leaves the
                // captured Arc pointing at a shut-down pool — every REQ
                // below would silently return nothing for the session. The
                // same outer re-read pattern the provenance listener above
                // uses to survive rebuilds.
                let Some(client) = nostr_client::get_client() else {
                    return;
                };
                if !std::sync::Arc::ptr_eq(&client, &captured_client) {
                    log::info!(
                        "Coverage backfill aborted: client rebuilt during deferral (login/logout)"
                    );
                    return;
                }
                // Indexers connect via pool.connect() during post-login
                // init; cold TLS handshakes take 3-5s each. Wait rather
                // than race them — the helper errors on zero connected
                // indexers, so fetching immediately after boot would
                // silently return nothing.
                if !wait_for_indexer_connected(&client, Duration::from_secs(15)).await {
                    log::info!("Coverage backfill skipped: no indexer connected in time");
                    return;
                }
                for chunk in missing.chunks(50) {
                    // Re-check per chunk: the indexer wait above can park
                    // up to 15s and chunks stagger 1s apart — a rebuild in
                    // that span must stop the sweep the same way.
                    let Some(client) = nostr_client::get_client() else {
                        return;
                    };
                    if !std::sync::Arc::ptr_eq(&client, &captured_client) {
                        log::info!(
                            "Coverage backfill aborted mid-sweep: client rebuilt (login/logout)"
                        );
                        return;
                    }
                    let chunk_pubkeys: Vec<PublicKey> = chunk
                        .iter()
                        .filter_map(|p| PublicKey::from_hex(p).ok())
                        .collect();
                    if chunk_pubkeys.is_empty() {
                        continue;
                    }
                    let filter =
                        Filter::new().authors(chunk_pubkeys).kind(Kind::RelayList);
                    // Kind 10002 is indexer data (AGENTS.md relay taxonomy):
                    // route through the sanctioned indexer helper. The old
                    // plain client.fetch_events targeted only READ-flagged
                    // relays and silently missed every DISCOVERY-only
                    // indexer — the wrong tier AND a boot-burst contributor.
                    match fetch_events_from_indexers(&client, filter, Duration::from_secs(10))
                        .await
                    {
                        Ok(events) => {
                            for event in events {
                                record_relay_list_from_event(&event);
                            }
                        }
                        Err(e) => {
                            log::warn!(
                                "Coverage indexer fetch failed for {} follows: {}",
                                chunk.len(),
                                e
                            );
                        }
                    }
                    // Stagger chunks so a large uncached tail doesn't land
                    // as one contiguous parse burst.
                    crate::platform::timer::sleep_ms(1_000).await;
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pk(hex: &str) -> PublicKey {
        PublicKey::parse(hex).unwrap()
    }

    #[test]
    fn connectable_relay_urls() {
        let _lock = crate::stores::nostr_client::proxy_test_lock();
        crate::stores::nostr_client::set_proxy_mirror(None);
        crate::services::admission_policy::seed_local_relays_for_tests(&[]);

        assert!(is_connectable_relay_url("wss://nos.lol"));
        assert!(is_connectable_relay_url("wss://relay.example.com/"));
        assert!(is_connectable_relay_url("wss://relay.damus.io"));
        assert!(is_connectable_public_relay_url("wss://relay.damus.io"));

        // Plain clearnet ws:// is not secure.
        assert!(!is_connectable_relay_url("ws://relay.jb55.com"));
        assert!(!is_connectable_public_relay_url("ws://relay.jb55.com"));

        // Loopback, RFC1918, link-local, metadata, and IPv4-mapped private wss:// must be rejected.
        for ssrf in [
            "wss://127.0.0.1:8443",
            "wss://[::1]:8443",
            "wss://localhost:8443",
            "wss://foo.localhost:8443",
            "wss://169.254.169.254/",
            "wss://192.168.1.1/",
            "wss://10.0.0.1/",
            "wss://[::ffff:127.0.0.1]:8443",
            "wss://user:pass@relay.damus.io",
        ] {
            assert!(
                !is_connectable_relay_url(ssrf),
                "is_connectable_relay_url must reject {ssrf}"
            );
            assert!(
                !is_connectable_public_relay_url(ssrf),
                "is_connectable_public_relay_url must reject {ssrf}"
            );
        }

        // Onion hosts can't dial without a SOCKS proxy.
        let onion_wss =
            "wss://spunnu5rjf6us3x4sh532dvetq2zybdnp3p5fhdpek4c433rezrq26qd.onion/";
        let onion_ws =
            "ws://2jsnlhfnelig5acq6iacydmzdbdmg7xwunm4xl6qwbvzacw4lwrjmlyd.onion";
        assert!(!is_connectable_relay_url(onion_wss));
        assert!(!is_connectable_relay_url(onion_ws));

        // When a native proxy is configured, both ws://*.onion and wss://*.onion are
        // connectable, while clearnet ws:// remains rejected.
        #[cfg(not(target_arch = "wasm32"))]
        {
            crate::stores::nostr_client::set_proxy_mirror(Some(
                "socks5h://127.0.0.1:9050".to_string(),
            ));
            assert!(is_connectable_relay_url(onion_ws));
            assert!(is_connectable_relay_url(onion_wss));
            assert!(is_connectable_public_relay_url(onion_ws));
            assert!(!is_connectable_relay_url("ws://relay.jb55.com"));
            crate::stores::nostr_client::set_proxy_mirror(None);
        }

        // Explicit LOCAL_RELAYS allowlists the exact local relay for main-pool
        // connections, while `is_connectable_public_relay_url` still rejects it.
        crate::services::admission_policy::seed_local_relays_for_tests(&[
            "ws://127.0.0.1:7777",
            "wss://192.168.1.42:8443",
        ]);
        assert!(is_connectable_relay_url("ws://127.0.0.1:7777"));
        assert!(is_connectable_relay_url("ws://127.0.0.1:7777/"));
        assert!(is_connectable_relay_url("wss://192.168.1.42:8443"));
        assert!(!is_connectable_relay_url("ws://127.0.0.1:7778"));
        assert!(!is_connectable_public_relay_url("ws://127.0.0.1:7777"));
        assert!(!is_connectable_public_relay_url("wss://192.168.1.42:8443"));
        crate::services::admission_policy::seed_local_relays_for_tests(&[]);

        // Junk never enters the coverage map.
        assert!(!is_connectable_relay_url("not a url"));
        assert!(!is_connectable_relay_url("http://example.com"));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[tokio::test]
    async fn temporary_write_grants_are_scoped_by_client_generation() {
        let relay_url = "wss://indexer-gen-test.example";
        let client1 = Client::default();
        client1
            .add_relay(relay_url)
            .capabilities(RelayCapabilities::DISCOVERY)
            .await
            .unwrap();
        let client2 = Client::default();
        client2
            .add_relay(relay_url)
            .capabilities(RelayCapabilities::DISCOVERY)
            .await
            .unwrap();

        let parsed = RelayUrl::parse(relay_url).unwrap();
        let r1 = client1.relay(parsed.clone()).await.unwrap().unwrap();
        let r2 = client2.relay(parsed.clone()).await.unwrap().unwrap();
        assert!(!r1.capabilities().load().can_write());
        assert!(!r2.capabilities().load().can_write());

        let urls = vec![relay_url.to_string()];
        let grant1 = acquire_temporary_write_grants_for_gen(&client1, &urls, 1001).await;
        assert!(r1.capabilities().load().can_write());

        // Advancing client_generation on a rebuilt Client must still grant GOSSIP
        // write capability on Client 2 even while Client 1's grant is active.
        let grant2 = acquire_temporary_write_grants_for_gen(&client2, &urls, 1002).await;
        assert!(
            r2.capabilities().load().can_write(),
            "Client 2 must receive GOSSIP write capability across client rebuilds"
        );

        // Dropping Client 1's grant strips Client 1 only, never Client 2.
        drop(grant1);
        assert!(!r1.capabilities().load().can_write());
        assert!(
            r2.capabilities().load().can_write(),
            "Dropping Client 1 grant must not strip Client 2 write capability"
        );

        drop(grant2);
        assert!(!r2.capabilities().load().can_write());
    }

    fn coverage_fixture() -> RelayCoverageMap {
        let author_a = "11".repeat(32);
        let author_b = "22".repeat(32);
        let author_c = "33".repeat(32);
        let mut map = RelayCoverageMap::default();
        map.user_relays.insert(
            author_a.clone(),
            UserRelayEntry::from_unmarked_urls(vec!["wss://r1".to_string(), "wss://r2".to_string()]),
        );
        map.user_relays.insert(
            author_b.clone(),
            UserRelayEntry::from_unmarked_urls(vec!["wss://r1".to_string(), "wss://r3".to_string()]),
        );
        // author_c is NOT part of the sync set; its relays must never rank.
        map.user_relays.insert(
            author_c,
            UserRelayEntry::from_unmarked_urls(vec!["wss://r9".to_string()]),
        );
        // Provenance for author_a repeats r1 (dedup per author) and adds r4.
        map.provenance.insert(
            author_a,
            vec!["wss://r1".to_string(), "wss://r4".to_string()],
        );
        // Hint puts r2 on author_b's coverage too.
        map.hints
            .insert(author_b, vec!["wss://r2".to_string()]);
        map
    }

    #[test]
    fn ranks_by_author_coverage_with_deterministic_ties() {
        let map = coverage_fixture();
        let authors = vec![pk(&"11".repeat(32)), pk(&"22".repeat(32))];

        // r1 (A+B) and r2 (A user_relays + B hint) both cover 2 authors;
        // tie breaks by URL ascending. r3/r4 cover 1 each, r9 is excluded.
        assert_eq!(
            map.top_relays_by_author_coverage(&authors, 4),
            vec![
                "wss://r1".to_string(),
                "wss://r2".to_string(),
                "wss://r3".to_string(),
                "wss://r4".to_string(),
            ]
        );
        // Budget respected…
        assert_eq!(
            map.top_relays_by_author_coverage(&authors, 2),
            vec!["wss://r1".to_string(), "wss://r2".to_string()]
        );
        // …and edge cases.
        assert!(map.top_relays_by_author_coverage(&authors, 0).is_empty());
        assert!(map.top_relays_by_author_coverage(&[], 5).is_empty());
    }

    #[test]
    fn counts_each_relay_once_per_author() {
        let map = coverage_fixture();
        let authors = vec![pk(&"11".repeat(32))];
        // Only author A: r1 appears in both user_relays and provenance but
        // must count once; ranking among single-author relays is by URL.
        assert_eq!(
            map.top_relays_by_author_coverage(&authors, 5),
            vec![
                "wss://r1".to_string(),
                "wss://r2".to_string(),
                "wss://r4".to_string(),
            ]
        );
    }

    #[test]
    fn user_relay_entry_preserves_read_write_separation() {
        let mut relays_map = std::collections::HashMap::new();
        relays_map.insert(
            RelayUrl::parse("wss://read-only.example.com").unwrap(),
            Some(RelayMetadata::Read),
        );
        relays_map.insert(
            RelayUrl::parse("wss://write-only.example.com").unwrap(),
            Some(RelayMetadata::Write),
        );
        relays_map.insert(
            RelayUrl::parse("wss://both.example.com").unwrap(),
            None,
        );
        let entry = UserRelayEntry::from_relays_map(&relays_map);
        let read = entry.for_purpose(RelayPurpose::Read);
        let write = entry.for_purpose(RelayPurpose::Write);
        assert!(read.iter().any(|u| u.contains("read-only")));
        assert!(read.iter().any(|u| u.contains("both")));
        assert!(!read.iter().any(|u| u.contains("write-only")));
        assert!(write.iter().any(|u| u.contains("write-only")));
        assert!(write.iter().any(|u| u.contains("both")));
        assert!(!write.iter().any(|u| u.contains("read-only")));
    }
}

#[cfg(test)]
mod gossip_sweep_tests {
    use super::*;

    #[test]
    fn only_dormant_gossip_only_relays_are_swept() {
        let gossip = RelayCapabilities::GOSSIP;
        let read_write = RelayCapabilities::READ | RelayCapabilities::WRITE;
        for status in [
            RelayStatus::Initialized,
            RelayStatus::Disconnected,
            RelayStatus::Terminated,
        ] {
            assert!(is_dormant_gossip_relay(gossip, status, false), "{status:?}");
        }
        for status in [RelayStatus::Connected, RelayStatus::Connecting, RelayStatus::Pending] {
            assert!(!is_dormant_gossip_relay(gossip, status, false), "{status:?} is in use");
        }
        assert!(!is_dormant_gossip_relay(read_write, RelayStatus::Disconnected, false));
        assert!(!is_dormant_gossip_relay(gossip, RelayStatus::Disconnected, true), "in use");
    }
}

#[cfg(test)]
mod bound_tests {
    use super::*;

    /// `RELAY_COVERAGE` is a GlobalSignal: writes need a Dioxus runtime and a
    /// current scope. The dom must outlive the guard: it owns the runtime.
    fn with_root_scope(f: impl FnOnce()) {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus::core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(dioxus::core::ScopeId::ROOT, f);
    }

    /// A distinct 32-byte hex key per index.
    fn hex_key(index: usize) -> String {
        (index as u32)
            .to_be_bytes()
            .repeat(8)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    #[test]
    fn every_map_is_bounded_and_clear_empties_all_three() {
        with_root_scope(|| {
            clear_coverage();
            // One more pubkey than the cap, through every record funnel.
            for index in 0..=MAX_TRACKED_PUBKEYS {
                let key = hex_key(index);
                record_user_relays(&key, &["wss://relay.example".to_string()]);
                record_provenance(&key, "wss://relay.example");
                record_relay_hint(&key, "wss://relay.example");
            }
            {
                let coverage = RELAY_COVERAGE.peek();
                assert_eq!(coverage.user_relays.len(), MAX_TRACKED_PUBKEYS);
                assert_eq!(coverage.provenance.len(), MAX_TRACKED_PUBKEYS);
                assert_eq!(coverage.hints.len(), MAX_TRACKED_PUBKEYS);
            }
            // Arbitrary eviction: whichever key the iterator yielded went; the
            // most recently recorded pubkey is present regardless.
            assert_eq!(coverage_size(), MAX_TRACKED_PUBKEYS);
            assert!(get_known_user_relays(&hex_key(MAX_TRACKED_PUBKEYS)).is_some());

            // The logout reset empties all three maps.
            clear_coverage();
            assert_eq!(coverage_size(), 0);
            assert!(known_coverage_urls().is_empty());
            assert_eq!(get_known_user_relays(&hex_key(MAX_TRACKED_PUBKEYS)), None);
        });
    }

    #[test]
    fn compute_outbox_plan_greedy_set_cover_preserves_all_authors_on_shared_relays() {
        let a1 = Keys::generate().public_key();
        let a2 = Keys::generate().public_key();
        let a3 = Keys::generate().public_key();

        let mut map = RelayCoverageMap::default();
        // Shared relay covers all 3 authors; each author also has a unique relay.
        for (pk, unique) in [
            (a1, "wss://u1.example.com"),
            (a2, "wss://u2.example.com"),
            (a3, "wss://u3.example.com"),
        ] {
            map.user_relays.insert(
                pk.to_hex(),
                UserRelayEntry {
                    read: vec![],
                    write: vec!["wss://shared.example.com".to_string(), unique.to_string()],
                    created_at: 0,
                },
            );
        }

        // With relays_per_author = 1, greedy set cover picks ONLY the single
        // shared relay and assigns all 3 authors to it without overwriting any.
        let plan_1 = map.compute_outbox_plan(&[a1, a2, a3], 1, 10);
        assert_eq!(plan_1.len(), 1);
        assert_eq!(plan_1[0].0.as_str(), "wss://shared.example.com");
        assert_eq!(plan_1[0].1.len(), 3);
        assert!(plan_1[0].1.contains(&a1));
        assert!(plan_1[0].1.contains(&a2));
        assert!(plan_1[0].1.contains(&a3));

        // With relays_per_author = 2, picks shared relay first + the 3 uniques.
        let plan_2 = map.compute_outbox_plan(&[a1, a2, a3], 2, 10);
        assert_eq!(plan_2.len(), 4);
        assert_eq!(plan_2[0].0.as_str(), "wss://shared.example.com");
    }

    #[test]
    fn trailing_slash_relay_urls_merge_in_ranking_and_outbox_plan() {
        let a1 = Keys::generate().public_key();
        let a2 = Keys::generate().public_key();
        let mut map = RelayCoverageMap::default();
        map.user_relays.insert(
            a1.to_hex(),
            UserRelayEntry {
                read: vec![],
                write: vec!["wss://shared.example.com/".to_string()],
                created_at: 100,
            },
        );
        map.user_relays.insert(
            a2.to_hex(),
            UserRelayEntry {
                read: vec![],
                write: vec!["wss://shared.example.com".to_string()],
                created_at: 100,
            },
        );
        map.provenance.insert(
            a1.to_hex(),
            vec!["wss://shared.example.com".to_string()],
        );

        let top = map.top_relays_by_author_coverage(&[a1, a2], 5);
        assert_eq!(top, vec!["wss://shared.example.com".to_string()]);

        let plan = map.compute_outbox_plan(&[a1, a2], 1, 5);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].0.as_str(), "wss://shared.example.com");
        assert_eq!(plan[0].1.len(), 2);
    }

    #[test]
    fn undated_hint_cannot_overwrite_timestamped_nip65_entry() {
        with_root_scope(|| {
            clear_coverage();
            let pk = hex_key(42);
            let nip65_entry = UserRelayEntry {
                read: vec!["wss://nip65-read.example.com".to_string()],
                write: vec!["wss://nip65-write.example.com".to_string()],
                created_at: 1_700_000_000,
            };
            record_user_relay_entry(&pk, nip65_entry.clone());
            // An undated nprofile hint (`created_at == 0`) must NOT clobber NIP-65!
            record_user_relays(&pk, &["wss://random-hint.example.com".to_string()]);
            assert_eq!(
                RELAY_COVERAGE.peek().user_relays.get(&pk),
                Some(&nip65_entry)
            );
            // Recording supplementary hints via `record_relay_hints` must NOT shadow
            // `user_relays` and must merge behind NIP-65 relays in `get_relays_for_pubkey`.
            record_relay_hints(&pk, &["wss://hint-extra.example.com".to_string()]);
            assert_eq!(
                RELAY_COVERAGE.peek().user_relays.get(&pk),
                Some(&nip65_entry)
            );
            let merged = get_relays_for_pubkey(&pk);
            assert_eq!(merged[0], "wss://nip65-write.example.com");
            assert!(merged.contains(&"wss://hint-extra.example.com".to_string()));
            clear_coverage();
        });
    }

    #[test]
    fn compute_follow_outbox_plan_handles_read_preference_blocks_fallback_and_e2e() {
        let a1 = Keys::generate().public_key();
        let a2 = Keys::generate().public_key();
        let a3 = Keys::generate().public_key(); // no NIP-65 record -> uncovered -> READ fallback

        let mut map = RelayCoverageMap::default();
        map.user_relays.insert(
            a1.to_hex(),
            UserRelayEntry {
                read: vec![],
                write: vec![
                    "wss://read-connected.example.com".to_string(),
                    "wss://blocked.example.com".to_string(),
                ],
                created_at: 100,
            },
        );
        map.user_relays.insert(
            a2.to_hex(),
            UserRelayEntry {
                read: vec![],
                write: vec!["wss://outbox-only.example.com".to_string()],
                created_at: 100,
            },
        );

        let read_relay = RelayUrl::parse("wss://read-connected.example.com").unwrap();
        let blocked = std::collections::HashSet::from(["wss://blocked.example.com".to_string()]);

        let plan = map.compute_follow_outbox_plan(
            &[a1, a2, a3],
            std::slice::from_ref(&read_relay),
            &blocked,
            None,
            2,
            25,
        );
        assert_eq!(plan.uncovered_authors, vec![a3]);
        assert!(
            !plan
                .relay_authors
                .iter()
                .any(|(u, _)| u.as_str().contains("blocked.example.com")),
            "blocked relay must be subtracted"
        );
        let read_assigned = plan
            .relay_authors
            .iter()
            .find(|(u, _)| u == &read_relay)
            .map(|(_, pks)| pks)
            .expect("connected READ relay chosen first and gets uncovered fallback");
        assert!(read_assigned.contains(&a1));
        assert!(read_assigned.contains(&a3));

        // E2E mode collapses all authors onto the single E2E relay.
        let e2e = RelayUrl::parse("ws://127.0.0.1:8080").unwrap();
        let e2e_plan = map.compute_follow_outbox_plan(
            &[a1, a2, a3],
            &[read_relay],
            &blocked,
            Some(&e2e),
            2,
            25,
        );
        assert_eq!(e2e_plan.relay_authors.len(), 1);
        assert_eq!(e2e_plan.relay_authors[0].0, e2e);
        assert_eq!(e2e_plan.relay_authors[0].1.len(), 3);
        assert!(e2e_plan.uncovered_authors.is_empty());
    }

    #[test]
    fn filter_connectable_gossip_relay_urls_rejects_ssrf_credentials_and_unproxied_onion() {
        let candidates = vec![
            "wss://relay.example.com".to_string(),
            "ws://relay2.example.org".to_string(), // upgrades to wss:// public
            "wss://127.0.0.1:8080".to_string(),
            "wss://10.0.0.1/ws".to_string(),
            "wss://169.254.169.254/latest/meta-data".to_string(),
            "wss://localhost:7777".to_string(),
            "wss://user:pass@relay.example.com".to_string(),
            "ws://abcdef1234567890.onion".to_string(),
            "wss://relay.example.com/path/with/.onion/segment".to_string(),
        ];
        let filtered = filter_connectable_gossip_relay_urls(&candidates, false);
        let strs: Vec<String> = filtered.iter().map(ToString::to_string).collect();
        assert!(strs.contains(&"wss://relay.example.com".to_string()));
        assert!(strs.contains(&"wss://relay2.example.org".to_string()));
        assert!(
            strs.contains(&"wss://relay.example.com/path/with/.onion/segment".to_string()),
            "non-onion host with .onion in path must not be falsely rejected"
        );
        assert!(!strs.iter().any(|u| u.contains("127.0.0.1")));
        assert!(!strs.iter().any(|u| u.contains("10.0.0.1")));
        assert!(!strs.iter().any(|u| u.contains("169.254.169.254")));
        assert!(!strs.iter().any(|u| u.contains("localhost")));
        assert!(!strs.iter().any(|u| u.contains("user:pass")));
        assert!(!strs.iter().any(|u| u.contains("abcdef1234567890.onion")));
    }

    #[test]
    fn release_ephemeral_waiter_cleans_connecting_and_raced_settled_refcounts() {
        let mut state = EphemeralState::default();
        let url = "wss://ephemeral.example.com".to_string();
        let norm = crate::utils::relay::normalize_known_relay_url(&url);

        // Case 1: Waiter times out while leader is still connecting -> decrements `entry.waiters`.
        let (tx, rx) = tokio::sync::watch::channel(None);
        state.connecting.insert(
            norm.clone(),
            EphemeralConnectingEntry {
                attempt_id: 7,
                tx,
                waiters: 2,
            },
        );
        let mut to_remove = Vec::new();
        release_ephemeral_waiter(&mut state, url.clone(), &norm, 7, &rx, &mut to_remove);
        assert_eq!(state.connecting.get(&norm).unwrap().waiters, 1);
        assert!(to_remove.is_empty());

        // Case 2: Leader settled `ConnectedEphemeral` right after timeout fired ->
        // decrements `in_use` and schedules force-remove once refcount reaches 0.
        let entry = state.connecting.remove(&norm).unwrap();
        state.in_use.insert(norm.clone(), 2);
        let _ = entry.tx.send(Some(EphemeralConnectOutcome::ConnectedEphemeral));

        release_ephemeral_waiter(&mut state, url.clone(), &norm, 7, &rx, &mut to_remove);
        assert_eq!(state.in_use.get(&norm), Some(&1));
        assert!(to_remove.is_empty());

        release_ephemeral_waiter(&mut state, url.clone(), &norm, 7, &rx, &mut to_remove);
        assert!(!state.in_use.contains_key(&norm));
        assert_eq!(to_remove, vec![url]);
    }
}
