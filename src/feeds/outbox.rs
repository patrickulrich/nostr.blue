//! Outbox routing: builds per-relay filter targets for targeted subscriptions.
//!
//! Author-scoped outbox routing using the SDK's
//! `client.subscribe(Vec<(RelayUrl, Vec<Filter>)>)` (per-URL filter lists).
//!
//! ## Algorithm
//!
//! 1. For each author, look up their write relays from local DB (kind 10002).
//! 2. Select up to `MIN_REDUNDANCY` (3) write relays per author.
//! 3. Group: `relay_url → set of authors`.
//! 4. Pre-add missing relays to the pool (SDK's `subscribe_targeted` ERRORS
//!    on unknown relay URLs — verified at `pool/mod.rs:941`).
//! 5. Chunk authors per relay to `MAX_AUTHORS_PER_FILTER` (200).
//! 6. Authors with no eligible write relays → `INDEXER_RELAYS` fallback
//!    with the full author list as safety net.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use instant::Instant;

use nostr::nips::nip65::{extract_relay_list, RelayMetadata};
use nostr::prelude::{Filter, Kind, PublicKey, RelayUrl, SubscriptionId};
use nostr_sdk::client::Client;
use nostr_sdk::relay::RelayCapabilities;

use super::repository::FeedDatabase;
use super::cursor::DEFAULT_LIVE_TAIL_SECS;
use nostr::event::FinalizeEvent;

/// Maximum write relays to use per author (3 relays so one
/// going down doesn't lose the author).
pub const MIN_REDUNDANCY: usize = 3;

/// Maximum authors per relay filter (avoid relay "filter items too large"
/// rejections).
pub const MAX_AUTHORS_PER_FILTER: usize = 200;

/// Indexer relays that get the full author list as a safety net.
pub const INDEXER_RELAYS: &[&str] = &["wss://relay.nostr.band", "wss://relay.damus.io"];

/// Cache TTL for author relay-list lookups (matches contacts cache: 5 min).
const RELAY_LIST_CACHE_TTL: Duration = Duration::from_secs(300);

/// Maximum time budget for outbox target construction.
const OUTBOX_BUILD_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum cached author relay-list entries. The 5-min TTL handles freshness;
/// this cap bounds memory for large/global feeds by evicting stale then oldest.
const MAX_RELAY_LIST_CACHE_ENTRIES: usize = 2000;

/// Cached relay list for a single author.
#[derive(Clone, Debug)]
struct CachedRelayList {
    write_relays: Vec<RelayUrl>,
    fetched_at: Instant,
}

impl CachedRelayList {
    fn is_stale(&self) -> bool {
        self.fetched_at.elapsed() > RELAY_LIST_CACHE_TTL
    }
}

/// Per-relay filter targets for outbox routing.
#[derive(Debug, Clone)]
pub struct OutboxTargets {
    /// Per-relay filter lists for `subscribe_targeted`.
    /// Each relay gets one or more filters (chunked to MAX_AUTHORS_PER_FILTER).
    pub targets: HashMap<RelayUrl, Vec<Filter>>,
    /// Authors that couldn't be routed to any pool relay.
    pub unrouted_authors: Vec<PublicKey>,
    /// Indexer safety-net filters (unrouted authors → INDEXER_RELAYS).
    pub indexer_filters: Vec<Filter>,
    /// All relay URLs that need to be in the pool (for pre-adding).
    pub required_relay_urls: HashSet<RelayUrl>,
}

impl OutboxTargets {
    /// Check if there are any targets to subscribe to.
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty() && self.indexer_filters.is_empty()
    }

    /// Total number of authors across all targets (with overlap from redundancy).
    pub fn total_author_slots(&self) -> usize {
        self.targets
            .values()
            .flatten()
            .filter_map(|f| f.authors.as_ref().map(|a| a.len()))
            .sum()
    }
}

/// Builds per-relay filter targets for outbox-routed subscriptions.
///
/// One instance per feed scope. Uses a 5-minute TTL cache for author relay
/// lists to avoid re-querying the database on every pagination.
pub struct OutboxRouter {
    client: Arc<Client>,
    db: Arc<dyn FeedDatabase>,
    relay_list_cache: Mutex<HashMap<PublicKey, CachedRelayList>>,
}

impl OutboxRouter {
    /// Construct with the SDK client and a FeedDatabase.
    pub fn new(client: Arc<Client>, db: Arc<dyn FeedDatabase>) -> Self {
        Self {
            client,
            db,
            relay_list_cache: Mutex::new(HashMap::new()),
        }
    }

    /// Construct with the production SdkDatabase from a Client.
    pub fn from_client(client: Arc<Client>) -> Self {
        let db = Arc::new(super::repository::SdkDatabase::from_client(&client));
        Self::new(client, db)
    }

    /// Look up an author's write relays from the local DB (kind 10002).
    /// Uses a 5-minute TTL cache.
    pub async fn get_write_relays(&self, author: &PublicKey) -> Vec<RelayUrl> {
        // Check cache first
        {
            let cache = self.relay_list_cache.lock().unwrap();
            if let Some(cached) = cache.get(author) {
                if !cached.is_stale() {
                    return cached.write_relays.clone();
                }
            }
        }

        // Query local DB for the author's kind 10002 relay list event
        let filter = Filter::new()
            .author(*author)
            .kind(Kind::RelayList)
            .limit(1);
        let write_relays = match self.db.query(filter).await {
            Ok(events) => {
                if let Some(event) = events.into_iter().next() {
                    // Extract write relays from the NIP-65 tags
                    let relays: Vec<RelayUrl> = extract_relay_list(&event)
                        .filter_map(|(url, metadata)| {
                            // Include relays marked as Write, or with no marker
                            // (no marker = both read and write per NIP-65)
                            match metadata {
                                Some(RelayMetadata::Write) | None => Some(url.clone()),
                                Some(RelayMetadata::Read) => None,
                            }
                        })
                        .take(MIN_REDUNDANCY)
                        .collect();
                    relays
                } else {
                    Vec::new()
                }
            }
            Err(e) => {
                log::warn!("Failed to query relay list for {}: {}", author, e);
                Vec::new()
            }
        };

        // Cache the result
        {
            let mut cache = self.relay_list_cache.lock().unwrap();
            cache.insert(
                *author,
                CachedRelayList {
                    write_relays: write_relays.clone(),
                    fetched_at: Instant::now(),
                },
            );
            // Bound growth: first drop all stale entries, then if still over
            // the cap evict the single oldest entry. Sweeping only on overflow
            // keeps the common (non-overflow) path cheap.
            if cache.len() > MAX_RELAY_LIST_CACHE_ENTRIES {
                cache.retain(|_, v| !v.is_stale());
                while cache.len() > MAX_RELAY_LIST_CACHE_ENTRIES {
                    // Evict the oldest = largest elapsed() (smallest fetched_at).
                    // Compare via elapsed() (Duration), NOT fetched_at: on native
                    // `instant::Instant` is a type alias for `std::time::Instant`,
                    // which does NOT impl Ord (only PartialOrd) — keying on
                    // fetched_at compiles on WASM but breaks desktop/mobile.
                    // Duration impls Ord on all platforms.
                    let oldest = cache
                        .iter()
                        .max_by_key(|(_, v)| v.fetched_at.elapsed())
                        .map(|(k, _)| *k);
                    match oldest {
                        Some(k) => {
                            cache.remove(&k);
                        }
                        None => break,
                    }
                }
            }
        }

        write_relays
    }

    /// Build per-relay filter targets for a set of authors.
    ///
    /// This is the main entry point for outbox routing. The caller provides
    /// the base filter (kinds, since/until, limit); the router distributes
    /// authors across relays based on their NIP-65 write relay lists.
    pub async fn build_targets(
        &self,
        authors: &[PublicKey],
        base_filter: Filter,
    ) -> OutboxTargets {
        if authors.is_empty() {
            return OutboxTargets {
                targets: HashMap::new(),
                unrouted_authors: Vec::new(),
                indexer_filters: Vec::new(),
                required_relay_urls: HashSet::new(),
            };
        }

        // Step 1-2: For each author, get up to MIN_REDUNDANCY write relays
        let mut relay_to_authors: HashMap<RelayUrl, HashSet<PublicKey>> = HashMap::new();
        let mut unrouted: Vec<PublicKey> = Vec::new();

        for author in authors {
            let write_relays = self.get_write_relays(author).await;
            if write_relays.is_empty() {
                unrouted.push(*author);
            } else {
                for relay_url in write_relays {
                    relay_to_authors
                        .entry(relay_url)
                        .or_default()
                        .insert(*author);
                }
            }
        }

        // Step 3: Get connected relay URLs from the pool
        let _connected_relays: HashSet<RelayUrl> = {
            let pool_relays = self.client.relays().await;
            pool_relays
                .into_iter()
                .filter(|(_, relay)| relay.status().is_connected())
                .map(|(url, _)| url)
                .collect()
        };

        // Step 4: Build per-relay filter lists, chunked to MAX_AUTHORS_PER_FILTER
        let mut targets: HashMap<RelayUrl, Vec<Filter>> = HashMap::new();
        let mut required_relay_urls: HashSet<RelayUrl> = HashSet::new();

        for (relay_url, author_set) in &relay_to_authors {
            // Include this relay even if not yet connected (we'll pre-add it)
            required_relay_urls.insert(relay_url.clone());

            // If relay is not connected AND not in the pool, we still include
            // it — the caller is responsible for pre-adding. But if it IS
            // connected, we definitely want it.
            // (We pre-add relays before this check, so the pool filter is more
            // lenient than existing-pool-members-only.)

            let sorted_authors: Vec<PublicKey> = {
                let mut auths: Vec<PublicKey> = author_set.iter().copied().collect();
                auths.sort();
                auths
            };

            // Chunk authors to MAX_AUTHORS_PER_FILTER
            for chunk in sorted_authors.chunks(MAX_AUTHORS_PER_FILTER) {
                let filter = base_filter.clone().authors(chunk.to_vec());
                targets
                    .entry(relay_url.clone())
                    .or_default()
                    .push(filter);
            }
        }

        // Step 5: Build indexer safety-net filters for unrouted authors only.
        // Routed authors are already covered by their own write relays;
        // sending the full list to indexers would duplicate load without
        // adding coverage.
        let mut indexer_filters = Vec::new();
        if !unrouted.is_empty() {
            for chunk in unrouted.chunks(MAX_AUTHORS_PER_FILTER) {
                let filter = base_filter.clone().authors(chunk.to_vec());
                indexer_filters.push(filter);
            }
            // Add indexer relays to required set
            for url_str in INDEXER_RELAYS {
                if let Ok(url) = RelayUrl::parse(url_str) {
                    required_relay_urls.insert(url);
                }
            }
        }

        OutboxTargets {
            targets,
            unrouted_authors: unrouted,
            indexer_filters,
            required_relay_urls,
        }
    }

    /// Ensure all required relay URLs are in the pool.
    ///
    /// Must be called BEFORE `subscribe_targeted` — the SDK errors with
    /// `RelayNotFound` if any URL is missing from the pool (verified at
    /// `pool/mod.rs:941`).
    ///
    /// Relays are added with GOSSIP-only flags (no READ/WRITE/DISCOVERY)
    /// so they are evictable by `cleanup_gossip_relays` (coverage.rs:407)
    /// after 5 minutes of inactivity. This prevents the pool from growing
    /// unbounded as the user's follow graph introduces new write relays.
    /// `subscribe_targeted` sends REQs to specific URLs regardless of flags.
    pub async fn ensure_relays_in_pool(&self, urls: &HashSet<RelayUrl>) {
        let existing: HashSet<RelayUrl> = self
            .client
            .relays()
            .all()
            .await
            .into_keys()
            .collect();

        for url in urls {
            if !existing.contains(url) {
                // Add with GOSSIP capability + ping only — evictable by cleanup_gossip_relays.
                match self
                    .client
                    .add_relay(url.clone())
                    .capabilities(RelayCapabilities::GOSSIP)
                    .ping(true)
                    .await
                {
                    Ok(true) => {
                        log::debug!("Added GOSSIP relay {} to pool for outbox routing", url);
                    }
                    Ok(false) => {
                        // Already in pool (possibly upgraded from a previous add).
                    }
                    Err(e) => {
                        log::debug!("Could not add relay {} to pool: {}", url, e);
                    }
                }
            }
        }
    }

    /// Issue outbox-routed subscriptions via targeted `client.subscribe`.
    ///
    /// Pre-adds all required relays, then subscribes with the given id.
    /// Returns the subscription ID used and the set of relay URLs that were
    /// actually targeted.
    pub async fn subscribe(
        &self,
        id: SubscriptionId,
        targets: &OutboxTargets,
    ) -> Result<HashSet<RelayUrl>, super::repository::FeedError> {
        // Pre-add missing relays
        self.ensure_relays_in_pool(&targets.required_relay_urls).await;

        // Build the (RelayUrl, Vec<Filter>) iterator for subscribe_targeted
        let mut targeted: Vec<(RelayUrl, Vec<Filter>)> = targets
            .targets
            .iter()
            .map(|(url, filters)| (url.clone(), filters.clone()))
            .collect();

        // Send the indexer safety-net filters to each indexer relay so that
        // authors with no discoverable write relays (unrouted) still receive
        // coverage. Without this, unrouted authors get zero subscriptions.
        // (Indexer relays are already in the pool via `required_relay_urls`
        // above, satisfying `subscribe_targeted`'s pool-membership check.)
        if !targets.indexer_filters.is_empty() {
            for url_str in INDEXER_RELAYS {
                if let Ok(url) = RelayUrl::parse(url_str) {
                    targeted.push((url, targets.indexer_filters.clone()));
                }
            }
        }

        if targeted.is_empty() {
            return Ok(HashSet::new());
        }

        // Capture the targeted relay set before `targeted` is moved into the call.
        let targeted_urls: HashSet<RelayUrl> =
            targeted.iter().map(|(url, _)| url.clone()).collect();

        // One REQ carrying a full Vec<Filter> per URL. The wrapper retries
        // with the pool members that are still there should a relay drop out
        // between the snapshot above and here, and falls back to pool-auto
        // only when none survive.
        crate::stores::subscription_manager::subscribe_target_with_id(
            &self.client,
            crate::stores::subscription_manager::SubTarget::Targeted(targeted),
            None,
            id,
        )
        .await
        .map_err(|e| super::repository::FeedError::Client(e.to_string()))?;

        Ok(targeted_urls)
    }

    /// Invalidate the relay-list cache for a specific author (e.g. when
    /// their kind 10002 event changes).
    pub fn invalidate_cache(&self, author: &PublicKey) {
        let mut cache = self.relay_list_cache.lock().unwrap();
        cache.remove(author);
    }

    /// Clear the entire relay-list cache.
    pub fn clear_cache(&self) {
        let mut cache = self.relay_list_cache.lock().unwrap();
        cache.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feeds::repository::InMemoryDatabase;
    use nostr::prelude::{EventBuilder, Keys, Kind, Timestamp};

    fn make_relay_list_event(author: &Keys, relays: &[(&str, Option<RelayMetadata>)]) -> nostr::event::Event {
        let tags: Vec<nostr::event::Tag> = relays
            .iter()
            .map(|(url, metadata)| {
                nostr::event::Tag::from(nostr::nips::nip65::Nip65Tag::RelayMetadata {
                    relay_url: RelayUrl::parse(url).unwrap(),
                    metadata: *metadata,
                })
            })
            .collect();
        EventBuilder::new(Kind::RelayList, "")
            .tags(tags)
            .custom_created_at(Timestamp::now())
            .finalize(author)
            .unwrap()
    }

    #[tokio::test]
    async fn get_write_relays_extracts_from_kind_10002() {
        let db = Arc::new(InMemoryDatabase::new());
        let keys = Keys::generate();
        let event = make_relay_list_event(
            &keys,
            &[
                ("wss://relay1.example.com", Some(RelayMetadata::Write)),
                ("wss://relay2.example.com", Some(RelayMetadata::Read)),
                ("wss://relay3.example.com", None), // both read+write
            ],
        );
        db.insert(event);

        // We can't easily construct a Client in tests, but we can test the
        // DB query + relay-list extraction logic directly.
        let filter = Filter::new()
            .author(keys.public_key())
            .kind(Kind::RelayList)
            .limit(1);
        let results = db.query(filter).await.unwrap();
        assert_eq!(results.len(), 1);

        let event = &results[0];
        let write_relays: Vec<RelayUrl> = extract_relay_list(event)
            .filter_map(|(url, metadata)| match metadata {
                Some(RelayMetadata::Write) | None => Some(url.clone()),
                Some(RelayMetadata::Read) => None,
            })
            .collect();
        assert_eq!(write_relays.len(), 2); // relay1 (Write) + relay3 (None=both)
        assert!(write_relays.contains(&RelayUrl::parse("wss://relay1.example.com").unwrap()));
        assert!(write_relays.contains(&RelayUrl::parse("wss://relay3.example.com").unwrap()));
    }

    #[test]
    fn outbox_targets_is_empty_when_no_authors() {
        let targets = OutboxTargets {
            targets: HashMap::new(),
            unrouted_authors: Vec::new(),
            indexer_filters: Vec::new(),
            required_relay_urls: HashSet::new(),
        };
        assert!(targets.is_empty());
    }

    #[test]
    fn outbox_targets_not_empty_with_targets() {
        let mut targets_map = HashMap::new();
        targets_map.insert(
            RelayUrl::parse("wss://relay.example.com").unwrap(),
            vec![Filter::new().kind(Kind::TextNote)],
        );
        let targets = OutboxTargets {
            targets: targets_map,
            unrouted_authors: Vec::new(),
            indexer_filters: Vec::new(),
            required_relay_urls: HashSet::new(),
        };
        assert!(!targets.is_empty());
    }

    #[test]
    fn min_redundancy_is_three() {
        assert_eq!(MIN_REDUNDANCY, 3);
    }

    #[test]
    fn max_authors_per_filter_is_200() {
        assert_eq!(MAX_AUTHORS_PER_FILTER, 200);
    }
}
