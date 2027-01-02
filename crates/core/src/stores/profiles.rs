use nostrblue_protocol::CompactSortExt;
use crate::stores::nostr_client;
use crate::utils::format::truncate_pubkey;
use chrono::{DateTime, Utc};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use lru::LruCache;
use nostr_sdk::prelude::{Event, Filter, FromBech32, Kind, Metadata, PublicKey};

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::time::Duration;

fn now_utc() -> DateTime<Utc> {
    DateTime::from_timestamp(crate::platform::timestamp::now_secs() as i64, 0)
        .unwrap_or(DateTime::UNIX_EPOCH)
}
/// Birthday information per NIP-24
/// Each field is optional to allow partial dates
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Birthday {
    pub year: Option<u16>,
    pub month: Option<u8>,
    pub day: Option<u8>,
}
impl Birthday {
}
/// User profile metadata from Kind 0 events
///
/// Implements custom [`PartialEq`] that intentionally excludes freshness
/// bookkeeping timestamps (`fetched_at`, `last_revalidated_at`) so
/// `PROFILE_REGISTRY`'s `EntityMap` suppresses no-op re-renders whenever a
/// background revalidation confirms identical profile metadata.
#[derive(Clone, Debug)]
pub struct Profile {
    pub pubkey: String,
    pub name: Option<String>,
    pub display_name: Option<String>,
    pub about: Option<String>,
    pub picture: Option<String>,
    pub banner: Option<String>,
    pub nip05: Option<String>,
    pub lud16: Option<String>,
    pub lud06: Option<String>,
    /// Optional Bitcoin Cash CashAddr from custom `kind:0` `bch_address` (bare or prefixed).
    pub bch_address: Option<String>,
    /// Optional CLINK payment offer (`noffer1…`) from `kind:0` JSON `clink_offer` or `["clink_offer", ...]` tag.
    pub clink_offer: Option<String>,
    /// Optional market-spec `payment_preference` (`manual` | `ecash` | `lud16`) from
    /// kind-0 `["payment_preference", ...]` tag or JSON content.
    pub payment_preference: Option<String>,
    pub website: Option<String>,
    /// Whether this account is a bot (NIP-24)
    pub bot: Option<bool>,
    /// Birthday information (NIP-24)
    pub birthday: Option<Birthday>,
    /// `created_at` of the kind-0 event this Profile was parsed from. Drives
    /// freshness decisions (strictly-newer replacement, 24h revalidation).
    /// `None` when unknown (e.g. built from a bare `Metadata`).
    #[allow(clippy::redundant_field_names)]
    pub event_created_at: Option<u64>,
    pub fetched_at: DateTime<Utc>,
    /// When this profile was last revalidated against
    /// indexers/outbox — stamped on BOTH outcomes (newer snapshot found AND
    /// nothing newer). Without it, `needs_revalidation` gated on the kind-0
    /// event's age (almost always >24h for infrequent posters), triggering a
    /// background refetch on every profile view forever.
    pub last_revalidated_at: Option<DateTime<Utc>>,
    /// Raw metadata JSON for preserving unknown fields during updates
    /// This prevents loss of custom metadata fields when updating profile picture/banner
    pub raw_metadata_json: Option<String>,
}

impl PartialEq for Profile {
    fn eq(&self, other: &Self) -> bool {
        self.pubkey == other.pubkey
            && self.name == other.name
            && self.display_name == other.display_name
            && self.about == other.about
            && self.picture == other.picture
            && self.banner == other.banner
            && self.nip05 == other.nip05
            && self.lud16 == other.lud16
            && self.lud06 == other.lud06
            && self.bch_address == other.bch_address
            && self.clink_offer == other.clink_offer
            && self.payment_preference == other.payment_preference
            && self.website == other.website
            && self.bot == other.bot
            && self.birthday == other.birthday
            && self.event_created_at == other.event_created_at
            && self.raw_metadata_json == other.raw_metadata_json
    }
}
impl Profile {
    /// Display name falling back to `name`, treating empty or whitespace-only
    /// values as unset. Fields are also filtered at construction; this is the
    /// belt-and-braces accessor for `PROFILE_CACHE` consumers.
    pub fn resolved_name(&self) -> Option<String> {
        self.display_name
            .as_ref()
            .filter(|n| !n.trim().is_empty())
            .or_else(|| self.name.as_ref().filter(|n| !n.trim().is_empty()))
            .cloned()
    }
    /// Get the display name, falling back to name or truncated pubkey
    pub fn get_display_name(&self) -> String {
        if let Some(display_name) = &self.display_name
            && !display_name.trim().is_empty() {
                return display_name.clone();
            }
        if let Some(name) = &self.name
            && !name.trim().is_empty() {
                return name.clone();
            }
        truncate_pubkey(&self.pubkey)
    }
    /// Whether this profile should be revalidated against indexers/outbox
    /// in the background. Two distinct axes:
    /// - **Freshness**: `event_created_at` tells whether a newer snapshot
    ///   could exist (consulted by the strictly-newer replacement guard,
    ///   and as a staleness anchor here — see below).
    /// - **Check throttling**: this method gates on when we last CHECKED —
    ///   `last_revalidated_at` (stamped on both outcomes) falling back to
    ///   the source event's `event_created_at` (DATA age: DB-warmed
    ///   snapshots were read from local storage, never network-checked, so
    ///   their insertion time must not mask an old source event), then to
    ///   `fetched_at` (undated entries: stubs, NIP-05 seeds, empty
    ///   profiles) — so an infrequent poster's profile is checked at most
    ///   once per TTL instead of on every view.
    ///
    /// **Cache integrity invariant**: Because undated entries suppress
    /// revalidation for `CACHE_TTL_SECONDS` (24h), callers MUST NOT insert
    /// unsigned, payment-stripped third-party HTTP profile stubs (such as
    /// social-graph directory summaries) into `PROFILE_CACHE`.
    pub fn needs_revalidation(&self) -> bool {
        let last_check = self
            .last_revalidated_at
            .or_else(|| {
                self.event_created_at
                    .and_then(|secs| DateTime::from_timestamp(secs as i64, 0))
            })
            .unwrap_or(self.fetched_at);
        now_utc()
            .signed_duration_since(last_check)
            .num_seconds()
            .max(0)
            >= CACHE_TTL_SECONDS
    }
    /// Return the account's Lightning payment destination (`lud16` preferred,
    /// falling back to `lud06`), trimmed and guaranteed non-empty.
    pub fn lightning_destination(&self) -> Option<&str> {
        self.lud16
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| self.lud06.as_deref().map(str::trim).filter(|s| !s.is_empty()))
    }
    /// Read the market-spec `payment_preference` from kind-0 tags or metadata content
    /// (`manual` | `ecash` | `lud16`). Returns None when unset (defaults to `manual`).
    pub fn payment_preference(&self) -> Option<String> {
        if let Some(pref) = self
            .payment_preference
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(pref.to_ascii_lowercase());
        }
        let json = self.raw_metadata_json.as_ref()?;
        let parsed: serde_json::Value = serde_json::from_str(json).ok()?;
        parsed
            .get("payment_preference")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase())
    }
    /// Get the avatar URL, with Dicebear fallback
    pub fn get_avatar_url(&self) -> String {
        if let Some(picture) = &self.picture
            && !picture.trim().is_empty() {
                if picture.starts_with("https://") {
                    return picture.clone();
                } else if let Some(stripped) = picture.strip_prefix("http://") {
                    return format!("https://{}", stripped);
                }
            }
        nostrblue_protocol::identicon::identicon_data_url(&self.pubkey)
    }
}
/// LRU cache with max capacity of 5000 profiles to prevent unbounded memory growth
/// Increased from 1000 to better serve power users who follow many accounts
pub static PROFILE_CACHE: std::sync::LazyLock<std::sync::Mutex<LruCache<String, Profile>>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(5000).unwrap()))
    });
/// Serializes unit tests that mutate the process-wide `PROFILE_CACHE` static
/// (notably `account_reset::tests::registry_resets_every_listed_signal`).
#[cfg(any(test, feature = "test-support"))]
pub static PROFILE_CACHE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// O(1) per-pubkey reactive profile registry backed by `SelectorScope::hash_child_unmapped`.
/// Components using [`get_profile_tracked`] re-render ONLY when their specific
/// pubkey's metadata changes, avoiding O(N×M) wakeups on `PROFILE_CACHE_VERSION`.
pub static PROFILE_REGISTRY: crate::stores::entity_store::GlobalEntityStore<String, Profile> =
    Global::new(|| crate::stores::entity_store::EntityMap::new(5000));

fn mirror_profile_to_registry(profile: &Profile) {
    use crate::stores::entity_store::EntityStoreExt;
    if dioxus::core::Runtime::try_current().is_some() {
        PROFILE_REGISTRY
            .resolve()
            .insert_entry(profile.pubkey.clone(), profile.clone());
    }
    sync_profile_to_roster(profile);
}

fn sync_profile_to_roster(profile: &Profile) {
    if !profile_has_identity(profile) {
        return;
    }
    crate::stores::account_roster::sync_profile_metadata(
        &profile.pubkey,
        profile.resolved_name(),
        profile.picture.clone(),
        profile.nip05.clone(),
    );
}

/// Insert DB-warmed contact/self profiles into `PROFILE_CACHE` AND mirror
/// every inserted entry into `PROFILE_REGISTRY` (and `account_roster`),
/// bumping `PROFILE_CACHE_VERSION` once if any entry was inserted.
pub fn insert_db_warmed_profiles(entries: &[(PublicKey, Metadata, Option<u64>)]) -> usize {
    let mut newly_inserted: Vec<Profile> = Vec::new();
    {
        let mut cache = PROFILE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        for (pk, metadata, created_at) in entries {
            let pk_hex = pk.to_hex();
            if cache.peek(&pk_hex).is_some() {
                continue;
            }
            let mut profile = metadata_to_profile(pk_hex.clone(), metadata);
            profile.event_created_at = *created_at;
            cache.put(pk_hex, profile.clone());
            newly_inserted.push(profile);
        }
    }
    let count = newly_inserted.len();
    if count > 0 {
        for profile in &newly_inserted {
            mirror_profile_to_registry(profile);
        }
        bump_cache_version();
    }
    count
}

/// Warm a single pubkey (such as the signed-in user) immediately from the
/// local SDK database into `PROFILE_CACHE`, `PROFILE_REGISTRY`, and
/// `account_roster` without waiting for network relays.
pub async fn warm_profile_from_db(pubkey: PublicKey) -> Option<Profile> {
    let client = nostr_client::get_client()?;
    let filter = Filter::new().kind(Kind::Metadata).author(pubkey);
    let db_events = client.database().query(filter).await.ok()?;
    let newest = newest_metadata_by_author(db_events.into_iter().collect())
        .into_iter()
        .next()?;
    let profile = parse_profile_event(&newest).ok()?;
    let winner = upsert_profile_newest_wins(&profile);
    bump_cache_version();
    Some(winner)
}

/// Clear in-memory profile caches on account switch / logout.
pub fn clear_cache() {
    use crate::stores::entity_store::EntityStoreExt;
    PROFILE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    PROFILE_EXHAUSTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    if dioxus::core::Runtime::try_current().is_some() {
        PROFILE_REQUEST_QUEUE.write().clear();
        PROFILE_FETCH_ERRORED.write().clear();
        RECENT_FEED_PUBKEYS.write().clear();
        PROFILE_REGISTRY.resolve().clear_entries();
        bump_cache_version();
    }
}
/// Bumped every time a profile is inserted into `PROFILE_CACHE` (or a
/// background batch completes). Components drive their memo/effect re-runs
/// off this signal so they react to cache mutations without polling or
/// spawn chains. See `note_card.rs` for the consumer pattern.
///
/// This is the *cache-content* version. Consumers that only render the
/// request queue (pending-request indicators, the app-shell drain) should
/// key on [`PROFILE_QUEUE_VERSION`] instead: this one moves with every
/// profile insert, dozens of times per feed page.
pub static PROFILE_CACHE_VERSION: GlobalSignal<u64> = Signal::global(|| 0);
/// Pending pubkeys requested by components (e.g. NoteCards) that don't yet
/// have a cached profile. Drained on a 200ms debounce by a top-level effect
/// in the app shell, which calls `fetch_profiles_batch_native` once for the
/// whole batch. This collapses the per-NoteCard N+1 REQ pattern into a single
/// batched REQ.
pub static PROFILE_REQUEST_QUEUE: GlobalSignal<HashSet<String>> =
    Signal::global(HashSet::new);
/// Bumped only when the *length* of `PROFILE_REQUEST_QUEUE` changes — a new
/// pubkey enqueued, or the drain taking the batch — never on cache inserts.
/// Queue-only consumers subscribe here and stay idle while
/// [`PROFILE_CACHE_VERSION`] moves with every profile insert.
///
/// Every writer of the queue goes through [`queue_profile_request`] or
/// [`take_profile_queue`]; a duplicate enqueue (already pending, or an
/// exhausted pubkey) moves neither version.
pub static PROFILE_QUEUE_VERSION: GlobalSignal<u64> = Signal::global(|| 0);
/// Event-driven notifier waking the single app-shell profile-queue drainer
/// without spawning overlapping timer tasks on every version bump.
pub static PROFILE_QUEUE_NOTIFY: std::sync::LazyLock<tokio::sync::Notify> =
    std::sync::LazyLock::new(tokio::sync::Notify::new);
/// Cooldown after which an exhausted pubkey becomes eligible for retry again.
const PROFILE_EXHAUSTED_COOLDOWN: Duration = Duration::from_secs(300); // 5 min
/// Max indexer-fetch attempts before a pubkey is considered exhausted.
const PROFILE_EXHAUSTED_MAX_ATTEMPTS: u8 = 2;
/// Pubkeys whose metadata fetch returned no event from the indexer relays.
/// Maps `pubkey -> (attempts, last_attempt)`. After
/// `PROFILE_EXHAUSTED_MAX_ATTEMPTS` attempts a pubkey is skipped by
/// `queue_profile_request` until `PROFILE_EXHAUSTED_COOLDOWN` elapses, so we
/// don't hammer the indexers for pubkeys that genuinely have no kind 0 (and
/// still retry later in case of a race or a late publish) — a dead-list
/// with bounded attempts.
pub static PROFILE_EXHAUSTED: std::sync::LazyLock<
    std::sync::Mutex<HashMap<String, (u8, universal_time::Instant)>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));
/// Pubkeys whose last batch lookup errored specifically because no indexer
/// relay was connected yet (cold start racing the TLS handshakes). Kept so
/// the recovery hook in `nip65::fetch_events_from_indexers` can re-enqueue
/// them — the enqueue moves `PROFILE_QUEUE_VERSION`, which re-arms the
/// app-shell drain — the moment an indexer connects. Without this, a
/// fully-errored batch leaves those pubkeys with no retry trigger until the
/// periodic sweep.
pub static PROFILE_FETCH_ERRORED: GlobalSignal<HashSet<String>> =
    Signal::global(HashSet::new);
/// The most recent set of feed-author pubkeys, updated by
/// `prefetch_author_metadata` after each feed page load. Used by the
/// periodic profile sweep (`start_profile_sweep`) as a safety net to
/// re-enqueue any pubkeys whose metadata is still missing — catching
/// profiles that were missed by the event-driven queue due to races,
/// timeouts, or component unmounts. The sweep iterates the full feed state.
pub static RECENT_FEED_PUBKEYS: GlobalSignal<HashSet<String>> = Signal::global(HashSet::new);
/// Default timeout for kind 0 metadata REQs. 10s accounts for cold WASM
/// starts where indexer TLS handshakes take 3-5s each, and for large batch
/// chunks (200 authors) where the indexer needs time to process. 15s EOSE
/// waits are the ecosystem norm; 10s is a reasonable middle ground.
const PROFILE_FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// Cap on the per-batch outbox rescue fan-out (see
/// `fetch_profiles_batch_native`): pubkeys the indexers confirmed missing
/// are retried against their own NIP-65 write relays, at most this many per
/// batch so a large feed can't stall the drain on targeted fetches.
const MAX_OUTBOX_RESCUE: usize = 10;
/// Concurrency width for outbox-rescue targeted fetches. Wide enough to hide
/// per-relay connect latency, narrow enough to bound simultaneous ephemeral
/// relay connections (shared with any other concurrent targeted fetchers).
const OUTBOX_RESCUE_CONCURRENCY: usize = 3;
/// Timeout for each outbox-rescue targeted metadata fetch. Shorter than
/// `PROFILE_FETCH_TIMEOUT` because these are single-author, single-kind REQs.
const OUTBOX_RESCUE_TIMEOUT: Duration = Duration::from_secs(6);
/// How long a cold-start chunk retry will wait for an indexer relay to
/// finish its TLS handshake before giving up (see the not-connected retry
/// in `fetch_profiles_batch_native`).
const INDEXER_CONNECT_WAIT: Duration = Duration::from_secs(8);
/// F2: soft wall-clock budget for the network tiers (indexer chunks +
/// outbox rescue) of one profile batch. Without it a batch can span
/// multiple sequential chunk fetches × 10s + an 8s connect-wait + rescue
/// (observed `profile_fetch` spans of 12–16.8s), delaying the drain that
/// paints every waiting card. On expiry the batch returns what it has:
/// chunk upserts already landed in `PROFILE_CACHE` are painted, unresolved
/// pubkeys stay retryable (exhaustion marking is skipped — un-run chunks
/// were not confirmed misses), and the next drain re-fetches only what is
/// still missing.
/// Total network-tier budget for a single profile drain batch.
/// Must exceed `INDEXER_CONNECT_WAIT` (8s) + chunk EOSE wait so cold starts
/// waiting on indexer TLS handshakes are not aborted before the first chunk runs.
const PROFILE_BATCH_NETWORK_BUDGET_MS: u32 = 15_000;
/// Increment the cache version. Callers should invoke this after any insert
/// into `PROFILE_CACHE` so memoized readers re-evaluate. Uses `with_mut` to
/// avoid the RHS-then-LHS borrow-aliasing panic on
/// `dioxus-signals-0.7.9/src/global/mod.rs:100` that occurs when `.peek()`
/// and `.write()` overlap on the same signal.
pub fn bump_cache_version() {
    if dioxus::core::Runtime::try_current().is_some() {
        PROFILE_CACHE_VERSION.with_mut(|v| *v = v.wrapping_add(1));
    }
}
/// Increment the queue version (same `with_mut` discipline as
/// [`bump_cache_version`], for the same borrow-aliasing reason).
pub fn bump_queue_version() {
    PROFILE_QUEUE_VERSION.with_mut(|v| *v = v.wrapping_add(1));
}
/// Returns true if a pubkey is within its exhaustion cooldown (too many
/// failed indexer fetches recently) and should not be re-queued.
pub fn is_profile_exhausted(pubkey: &str) -> bool {
    let exh = PROFILE_EXHAUSTED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((attempts, last)) = exh.get(pubkey)
        && *attempts >= PROFILE_EXHAUSTED_MAX_ATTEMPTS
            && last.elapsed() < PROFILE_EXHAUSTED_COOLDOWN
        {
            return true;
        }
    false
}
/// Bump the exhaustion counter for pubkeys whose metadata was not returned by
/// the indexers. Clears the entry for pubkeys that *were* found.
fn update_exhaustion(found: &HashSet<String>, not_found: impl Iterator<Item = String>) {
    let mut exh = PROFILE_EXHAUSTED.lock().unwrap_or_else(|e| e.into_inner());
    let now = universal_time::Instant::now();
    for pk in found {
        exh.remove(pk);
    }
    for pk in not_found {
        let entry = exh.entry(pk).or_insert((0, now));
        entry.0 = entry.0.saturating_add(1);
        entry.1 = now;
    }
    const MAX_EXHAUSTED_ENTRIES: usize = 5000;
    if exh.len() > MAX_EXHAUSTED_ENTRIES {
        let mut by_age: Vec<(String, universal_time::Instant)> =
            exh.iter().map(|(k, (_, ts))| (k.clone(), *ts)).collect();
        by_age.sort_compact_by_key(|(_, ts)| *ts);
        let to_drop = exh.len() - MAX_EXHAUSTED_ENTRIES;
        for (k, _) in by_age.into_iter().take(to_drop) {
            exh.remove(&k);
        }
    }
}
/// Clear all profile-exhaustion entries, re-enabling fetches for every
/// suppressed pubkey. Called when the indexer state fundamentally changes —
/// indexers (re)connected after a disconnected window, or `INDEXER_RELAYS`
/// repopulated from the user's kind 10086 list — because misses recorded
/// during such windows were likely taken against the wrong or dead relay
/// set, not genuinely missing metadata (issue #374). The periodic sweep
/// (`start_profile_sweep`) re-enqueues the still-missing pubkeys.
pub fn reset_profile_exhaustion() {
    let mut exh = PROFILE_EXHAUSTED.lock().unwrap_or_else(|e| e.into_inner());
    let cleared = exh.len();
    exh.clear();
    if cleared > 0 {
        log::info!("Reset {cleared} exhausted profile(s) after indexer state change");
    }
}
/// Enqueue a pubkey for batched metadata fetching. Bumps
/// `PROFILE_QUEUE_VERSION` only (the queue grew), which is what the
/// app-shell drain effect (`routes/mod.rs`) keys on. The cache-content
/// version is deliberately not moved here: an enqueue is not a cache
/// mutation, and moving it re-ran every card subscribed to the cache — the
/// enqueue-then-re-render-then-enqueue churn this split removes. Skips
/// pubkeys that are within their exhaustion cooldown (recent repeated
/// indexer misses) to avoid hammering the indexers for pubkeys that
/// genuinely have no kind 0. A pubkey that is already pending is a no-op
/// and bumps nothing.
pub fn queue_profile_request(pubkey: String) {
    if is_profile_exhausted(&pubkey) {
        return;
    }
    let mut q = PROFILE_REQUEST_QUEUE.write();
    if q.insert(pubkey) {
        drop(q);
        bump_queue_version();
        PROFILE_QUEUE_NOTIFY.notify_one();
    }
}
/// Record pubkeys whose batch chunk errored with the indexers-not-connected
/// cold-start error, so [`retry_profile_fetch_errors`] can revive them.
fn record_profile_fetch_errored(pubkeys: impl IntoIterator<Item = String>) {
    let mut errored = PROFILE_FETCH_ERRORED.write();
    for pk in pubkeys {
        errored.insert(pk);
    }
}
/// Re-enqueue pubkeys that failed while the indexers were disconnected.
/// Called from the `INDEXERS_EVER_DOWN` recovery hook in
/// `nip65::fetch_events_from_indexers` — by then at least one indexer is
/// connected, so the retry hits a live relay set.
pub(crate) fn retry_profile_fetch_errors() {
    let errored: Vec<String> = PROFILE_FETCH_ERRORED.write().drain().collect();
    if errored.is_empty() {
        return;
    }
    log::info!(
        "Retrying {} profile fetch(es) after indexer reconnection",
        errored.len()
    );
    for pk in errored {
        // `queue_profile_request` re-checks exhaustion (a no-op for
        // suppressed pubkeys) and bumps the queue version once per new
        // insert, which is what re-arms the app-shell drain.
        queue_profile_request(pk);
    }
}
/// Drain pending requests, fetching missing profiles in a single batched REQ.
/// Called by the app-shell `use_effect` (see `src/routes/mod.rs`). Safe to
/// call from anywhere; an empty queue is a no-op.
pub async fn drain_profile_queue() {
    let pending = take_profile_queue();
    if pending.is_empty() {
        return;
    }
    let mut pubkeys: HashSet<PublicKey> = HashSet::new();
    for pk_str in &pending {
        if let Ok(pk) = PublicKey::from_bech32(pk_str).or_else(|_| PublicKey::from_hex(pk_str)) {
            pubkeys.insert(pk);
        }
    }
    if pubkeys.is_empty() {
        return;
    }
    if let Err(e) = fetch_profiles_batch_native(pubkeys).await {
        log::warn!("drain_profile_queue batch fetch failed: {e}");
    }
    bump_cache_version();
}
/// Take the whole pending batch out of the queue — the drain's first step.
/// Bumps `PROFILE_QUEUE_VERSION` only when that changed the queue's length,
/// so an empty drain (the common case once the 200 ms debounce fires behind
/// another drain) moves no signal, and a drain effect keyed on the queue
/// version cannot re-trigger itself.
pub(crate) fn take_profile_queue() -> HashSet<String> {
    let pending = std::mem::take(&mut *PROFILE_REQUEST_QUEUE.write());
    if !pending.is_empty() {
        bump_queue_version();
    }
    pending
}
/// Cache TTL in seconds (24 hours)
/// Increased from 5 minutes to reduce network requests for stable profile data
pub const CACHE_TTL_SECONDS: i64 = 24 * 60 * 60;
/// Convert a Profile to nostr_sdk Metadata, populating all known fields.
pub fn profile_to_metadata(profile: &Profile) -> nostr::nips::nip01::Metadata {
    let mut metadata = nostr::nips::nip01::Metadata::new();
    if let Some(name) = &profile.name {
        metadata = metadata.name(name);
    }
    if let Some(display_name) = &profile.display_name {
        metadata = metadata.display_name(display_name);
    }
    if let Some(about) = &profile.about {
        metadata = metadata.about(about);
    }
    if let Some(picture) = &profile.picture
        && let Ok(url) = nostr::types::url::Url::parse(picture) {
            metadata = metadata.picture(url);
        }
    if let Some(banner) = &profile.banner
        && let Ok(url) = nostr::types::url::Url::parse(banner) {
            metadata = metadata.banner(url);
        }
    if let Some(website) = &profile.website
        && let Ok(url) = nostr::types::url::Url::parse(website) {
            metadata = metadata.website(url);
        }
    if let Some(nip05) = &profile.nip05 {
        metadata = metadata.nip05(nip05);
    }
    if let Some(lud16) = &profile.lud16 {
        metadata = metadata.lud16(lud16);
    }
    if let Some(lud06) = &profile.lud06 {
        metadata = metadata.lud06(lud06);
    }
    if let Some(bch_addr) = &profile.bch_address
        && !bch_addr.trim().is_empty()
    {
        let bare = nostrblue_protocol::bch_tips::strip_cashaddr_prefix(bch_addr)
            .unwrap_or_else(|_| bch_addr.trim().to_string());
        metadata
            .custom
            .insert("bch_address".to_string(), serde_json::Value::String(bare));
    }
    if let Some(offer) = &profile.clink_offer
        && !offer.trim().is_empty()
    {
        metadata.custom.insert(
            "clink_offer".to_string(),
            serde_json::Value::String(offer.trim().to_string()),
        );
    }
    if let Some(pref) = &profile.payment_preference
        && !pref.trim().is_empty()
    {
        metadata.custom.insert(
            "payment_preference".to_string(),
            serde_json::Value::String(pref.trim().to_ascii_lowercase()),
        );
    }
    metadata
}

/// Get a profile from cache only (synchronous, untracked)
pub fn get_profile(pubkey: &str) -> Option<nostr::nips::nip01::Metadata> {
    PROFILE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(pubkey)
        .map(profile_to_metadata)
}

/// Get a profile reactively with O(1) per-pubkey tracking via [`PROFILE_REGISTRY`].
/// Falls back to peeking `PROFILE_CACHE` if not yet mirrored.
pub fn get_profile_tracked(pubkey: &str) -> Option<nostr::nips::nip01::Metadata> {
    use crate::stores::entity_store::EntityStoreExt;
    let key = pubkey.to_string();
    PROFILE_REGISTRY
        .resolve()
        .get_tracked(&key)
        .map(|p| profile_to_metadata(&p))
        .or_else(|| get_profile(pubkey))
}
/// Fetch a profile from relays by pubkey
/// Returns cached profile immediately if available (even if stale),
/// and spawns a background refresh if stale
pub async fn fetch_profile(pubkey: String) -> Result<Profile, String> {
    if let Some(cached_profile) = PROFILE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(&pubkey)
        .cloned()
    {
        // `needs_revalidation` (not raw insertion age): a DB-warmed entry
        // whose source event is older than the TTL must refresh in the
        // background even though it was just inserted.
        if !cached_profile.needs_revalidation() {
            log::debug!("Using cached profile for {}", pubkey);
            return Ok(cached_profile);
        }
        log::debug!("Profile {} is stale, refreshing in background", pubkey);
        let pk = pubkey.clone();
        let cached = cached_profile;
        spawn(async move {
            let _ = fetch_profile_from_relays(&pk).await;
        });
        return Ok(cached);
    }
    fetch_profile_from_relays(&pubkey).await
}
/// Internal function to fetch profile and update cache.
///
/// Fetch a profile straight from relays, bypassing `PROFILE_CACHE` entirely.
/// Used when a cache entry exists but is unusable (e.g. a blank entry that
/// must not permanently suppress fetching).
///
/// Query path: SDK database (local) → indexer relays. We skip the general
/// relay step (`fetch_events_aggregated` → `client.fetch_events`) because
/// general/user relays frequently don't have kind 0 for arbitrary pubkeys,
/// and waiting for the empty response wastes up to `PROFILE_FETCH_TIMEOUT`
/// before the indexer fallback fires. The SDK database already ingests
/// metadata from all active subscriptions, so anything the general relays
/// would have returned is already in the DB. Indexers aggregate everyone's
/// metadata, making them the correct source for DB misses.
pub async fn fetch_profile_from_relays(pubkey: &str) -> Result<Profile, String> {
    log::info!("Fetching profile from database/indexers for {}", pubkey);
    let public_key = PublicKey::from_bech32(pubkey)
        .or_else(|_| PublicKey::from_hex(pubkey))
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    // 1. Check the SDK local database first (instant, no network). The DB
    //    can hold several kind-0 versions per author; fold to the newest
    //    instead of trusting an arbitrary `limit(1)` row. A folded snapshot
    //    that lacks identity (e.g. the author's pre-rebuild `{}`) — or one
    //    that is identity-bearing but not freshness-settled (the DB only
    //    holds what subscriptions ingested, so a kind 0 replaced on the
    //    network while this client was away must be re-checked) — is
    //    surfaced for immediate rendering but does NOT settle the lookup —
    //    the indexer tier below still runs for the fresher snapshot the DB
    //    never ingested.
    let mut db_fallback: Option<Profile> = None;
    if let Some(client) = nostr_client::get_client() {
        let filter = Filter::new().kind(Kind::Metadata).author(public_key);
        match client.database().query(filter).await {
            Ok(db_events) => {
                let newest = newest_metadata_by_author(db_events.into_iter().collect())
                    .into_iter()
                    .next();
                if let Some(event) = newest
                    && let Ok(profile) = parse_profile_event(&event) {
                        let winner = upsert_profile_newest_wins(&profile);
                        bump_cache_version();
                        if snapshot_settles(&winner) {
                            return Ok(winner);
                        }
                        db_fallback = Some(winner);
                    }
            }
            Err(e) => {
                log::warn!("Database query failed for profile {}: {}", pubkey, e);
            }
        }
    }
    // 2. Nothing settled from the DB → indexer relays (skip general relay
    //    fetch). Any COMPLETED indexer check stamps the revalidation
    //    throttle — found-a-newer-snapshot and confirmed-nothing-newer are
    //    both "checked" outcomes. (Without the stamp on the found-something
    //    path, profiles whose newest kind 0 predates the TTL — most of the
    //    network — re-query the indexers on every single call, forever.)
    //    Prefer the DB snapshot over the empty profile so callers render
    //    *something*. Genuine errors (below) leave the throttle unstamped
    //    for a retry.
    match fetch_profile_from_indexers(pubkey, public_key).await {
        Ok(profile) => {
            mark_profile_revalidated(&public_key.to_string());
            if profile_has_identity(&profile) {
                return Ok(profile);
            }
            Ok(db_fallback.unwrap_or(profile))
        }
        Err(e) => db_fallback.ok_or(e),
    }
}
/// Fetch a fresh kind-0 profile directly from indexers and connected relays,
/// bypassing BOTH the 24-hour `PROFILE_CACHE` TTL and the local SDK database
/// settlement shortcut.
///
/// Intended for payment/checkout preflight so merchant payout fields (`lud16`,
/// `lud06`, `bch_address`, `clink_offer`, `payment_preference`) are never read
/// from stale cache entries. Fails closed (`Err`) if both indexer and relay
/// queries fail rather than silently returning stale cached payment details.
pub async fn fetch_profile_fresh(pubkey: &str) -> Result<Profile, String> {
    let public_key = PublicKey::from_bech32(pubkey)
        .or_else(|_| PublicKey::from_hex(pubkey))
        .map_err(|e| format!("Invalid pubkey: {}", e))?;
    let pk_hex = public_key.to_hex();
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let filter = Filter::new()
        .kind(Kind::Metadata)
        .author(public_key)
        .limit(5);

    let indexer_fut = crate::stores::relay::nip65::fetch_events_from_indexers(
        &client,
        filter.clone(),
        PROFILE_FETCH_TIMEOUT,
    );
    let relay_fut = nostr_client::fetch_with_client(
        &client,
        nostr_client::FetchTarget::Auto(vec![filter]),
        nostr_client::FetchProfile::Ui,
    );
    let (indexer_res, relay_res) = futures::future::join(indexer_fut, relay_fut).await;

    let mut all_events: Vec<Event> = Vec::new();
    let mut any_ok = false;
    let mut err_parts: Vec<String> = Vec::new();
    match indexer_res {
        Ok(events) => {
            any_ok = true;
            all_events.extend(events);
        }
        Err(e) => err_parts.push(format!("indexers: {e}")),
    }
    match relay_res {
        Ok(events) => {
            any_ok = true;
            all_events.extend(events);
        }
        Err(e) => err_parts.push(format!("relays: {e}")),
    }
    if !any_ok {
        return Err(format!(
            "Failed to fetch fresh profile for {}: {}",
            pk_hex,
            err_parts.join("; ")
        ));
    }

    let verified: Vec<Event> = all_events
        .into_iter()
        .filter(|ev| ev.kind == Kind::Metadata && ev.pubkey == public_key && ev.verify().is_ok())
        .collect();
    if let Some(newest) = newest_metadata_by_author(verified).into_iter().next() {
        let parsed = parse_profile_event(&newest)?;
        upsert_profile_from_event(&newest);
        mark_profile_revalidated(&pk_hex);
        log::info!("Fetched fresh profile for {} from relays/indexers", pk_hex);
        return Ok(parsed);
    }

    mark_profile_revalidated(&pk_hex);
    Ok(empty_profile(&pk_hex))
}
async fn fetch_profile_from_indexers(
    pubkey: &str,
    public_key: PublicKey,
) -> Result<Profile, String> {
    // No client is an environment error, not a completed check: return Err
    // so the caller leaves the revalidation throttle unstamped (an empty
    // profile here would stamp it and suppress the indexer check for a
    // full TTL after a cold-boot race).
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let filter = Filter::new()
        .kind(Kind::Metadata)
        .author(public_key)
        .limit(1);
    // Delegate to the centralized indexer helper. Indexers are DISCOVERY-only
    // and `can_read()` includes DISCOVERY, so `fetch_events_from` works without
    // needing a READ flag (and without polluting broadcast subscriptions).
    match crate::stores::relay::nip65::fetch_events_from_indexers(
        &client,
        filter,
        PROFILE_FETCH_TIMEOUT,
    )
    .await
    {
        Ok(events) => {
            // `min()` = first under `Ord for Event` (descending created_at,
            // then id) — the newest snapshot regardless of arrival order.
            if let Some(event) = events.into_iter().min() {
                let profile = parse_profile_event(&event)?;
                let winner = upsert_profile_newest_wins(&profile);
                bump_cache_version();
                log::info!("Fetched profile for {} from indexer relays", pubkey);
                Ok(winner)
            } else {
                Ok(empty_profile(pubkey))
            }
        }
        Err(e) => {
            // Propagate: a genuine relay error is NOT a completed check —
            // the caller must leave the revalidation throttle unstamped so
            // the next view retries. (Converting the error into an empty
            // profile here used to flow into the unusable path, stamping
            // the throttle and suppressing retries for a full TTL after a
            // transient indexer outage.)
            log::warn!("Indexer profile fetch failed for {}: {}", pubkey, e);
            Err(e)
        }
    }
}
fn empty_profile(pubkey: &str) -> Profile {
    Profile {
        pubkey: pubkey.to_string(),
        name: None,
        display_name: None,
        about: None,
        picture: None,
        banner: None,
        nip05: None,
        lud16: None,
        lud06: None,
        bch_address: None,
        clink_offer: None,
        payment_preference: None,
        website: None,
        bot: None,
        birthday: None,
        event_created_at: None,
        fetched_at: now_utc(),
        last_revalidated_at: None,
        raw_metadata_json: None,
    }
}
/// Fold multiple kind-0 events down to the newest per author.
///
/// Indexers and the SDK database can return several versions of a
/// replaceable kind 0 (different relays holding different snapshots).
/// `PROFILE_CACHE.put` and the batch `results` map are last-write-wins, so
/// iterating arrival order would let an older version overwrite a newer one.
pub(crate) fn newest_metadata_by_author(events: Vec<Event>) -> Vec<Event> {
    let mut newest: HashMap<nostr::key::PublicKey, Event> = HashMap::new();
    for event in events {
        match newest.entry(event.pubkey) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(event);
            }
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                // Newest `created_at` wins; same-second ties break on the
                // SMALLER event id, matching the SDK's `Ord for Event`
                // (descending created_at, then ascending id) so the fold is
                // a deterministic total order.
                let replace = event.created_at > slot.get().created_at
                    || (event.created_at == slot.get().created_at
                        && event.id < slot.get().id);
                if replace {
                    slot.insert(event);
                }
            }
        }
    }
    newest.into_values().collect()
}

/// Extract `payment_preference` from Kind-0 `["payment_preference", value]` tags
/// first, falling back to the JSON metadata content field.
fn parse_kind0_payment_preference(
    metadata: &serde_json::Value,
    tags: &[nostr::event::Tag],
) -> Option<String> {
    tags.iter()
        .find_map(|tag| {
            let slice = tag.as_slice();
            (slice.first().map(String::as_str) == Some("payment_preference"))
                .then(|| slice.get(1).map(|s| s.trim()).filter(|s| !s.is_empty()))
                .flatten()
                .map(|s| s.to_ascii_lowercase())
        })
        .or_else(|| {
            metadata
                .get("payment_preference")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_ascii_lowercase())
        })
}

/// Parse a Kind 0 event into a Profile struct
pub fn parse_profile_event(event: &Event) -> Result<Profile, String> {
    let content = &event.content;
    // Blank content is a valid profile wipe (the author cleared their
    // replaceable kind 0) — parse as an empty profile, not an error. A
    // `Value::Null` makes every field lookup below return `None` (blank
    // content behaves as absent metadata).
    let metadata: serde_json::Value = if content.trim().is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_str(content).map_err(|e| format!("Failed to parse metadata JSON: {}", e))?
    };
    let bot = metadata.get("bot").and_then(|v| {
        if let Some(b) = v.as_bool() {
            Some(b)
        } else if let Some(s) = v.as_str() {
            match s.to_lowercase().as_str() {
                "true" | "1" | "yes" => Some(true),
                "false" | "0" | "no" => Some(false),
                _ => None,
            }
        } else {
            None
        }
    });
    let birthday = metadata.get("birthday").and_then(|v| {
        if v.is_object() {
            let year = v.get("year").and_then(|y| y.as_u64()).map(|y| y as u16);
            let month = v.get("month").and_then(|m| m.as_u64()).map(|m| m as u8);
            let day = v.get("day").and_then(|d| d.as_u64()).map(|d| d as u8);
            if year.is_some() || month.is_some() || day.is_some() {
                Some(Birthday { year, month, day })
            } else {
                None
            }
        } else {
            None
        }
    });
    Ok(Profile {
        pubkey: event.pubkey.to_string(),
        name: metadata
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        // Fall back to the camelCase `displayName` key some clients publish —
        // nostr_sdk's `Metadata` only reads snake_case and parks the camelCase
        // duplicate in `custom`, which would leave the profile nameless.
        display_name: metadata
            .get("display_name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                metadata
                    .get("displayName")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
            })
            .map(String::from),
        about: metadata
            .get("about")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        picture: metadata
            .get("picture")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        banner: metadata
            .get("banner")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        nip05: metadata
            .get("nip05")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        lud16: metadata
            .get("lud16")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        lud06: metadata
            .get("lud06")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        bch_address: nostrblue_protocol::bch_tips::parse_kind0_bch_address(content),
        clink_offer: nostrblue_protocol::clink::parse_kind0_clink_offer(
            content,
            event.tags.as_slice(),
        ),
        payment_preference: parse_kind0_payment_preference(&metadata, event.tags.as_slice()),
        website: metadata
            .get("website")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from),
        bot,
        birthday,
        event_created_at: Some(event.created_at.as_secs()),
        fetched_at: now_utc(),
        last_revalidated_at: None,
        raw_metadata_json: Some(content.clone()),
    })
}
/// Resolve the best display name from nostr_sdk `Metadata`, falling back to
/// `name` when `display_name` is unset.
///
/// Empty or whitespace-only values are treated as unset: some clients publish
/// `"display_name": ""`, which serde deserializes to `Some("")` and which
/// would otherwise mask the `name` field (`Option::or` only falls through on
/// `None`, not on `Some("")`).
pub fn display_name_or_name(metadata: &Metadata) -> Option<String> {
    metadata
        .display_name
        .as_ref()
        .filter(|n| !n.trim().is_empty())
        .or_else(|| metadata.name.as_ref().filter(|n| !n.trim().is_empty()))
        .cloned()
        .or_else(|| {
            // Some clients publish only the camelCase `displayName` key,
            // which nostr_sdk parks in `custom` (snake_case fields stay
            // `None`). Fall back to it so those profiles still render a name.
            metadata
                .custom
                .get("displayName")
                .and_then(|v| v.as_str())
                .filter(|n| !n.trim().is_empty())
                .map(|n| n.to_string())
        })
}

/// Cache a profile built from nostr_sdk `Metadata` (e.g. fetched by the
/// profile viewer's indexer/outbox race) so NoteCards and repeat visits
/// share it instead of re-fetching. Also clears any exhaustion entry so the
/// pubkey is immediately retryable by the batch queue.
///
/// Mirrors the insert pattern of the batch fetchers: put, drop the write
/// guard, then bump the version (`bump_cache_version` documents the
/// `AlreadyBorrowed` hazard of overlapping the two).
pub fn cache_profile(pubkey: &str, metadata: &Metadata, event_created_at: Option<u64>) {
    let mut profile = metadata_to_profile(pubkey.to_string(), metadata);
    profile.event_created_at = event_created_at;
    PROFILE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(profile.pubkey.clone(), profile.clone());
    mirror_profile_to_registry(&profile);
    PROFILE_EXHAUSTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(pubkey);
    bump_cache_version();
}

/// Evict a single profile from `PROFILE_CACHE` and `PROFILE_REGISTRY` (e.g., on
/// NIP-62 request-to-vanish).
pub fn evict_profile(pubkey: &str) {
    let removed = PROFILE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop(pubkey)
        .is_some();
    if dioxus::core::Runtime::try_current().is_some() {
        use crate::stores::entity_store::EntityStoreExt;
        let key = pubkey.to_string();
        PROFILE_REGISTRY.resolve().remove_entry(&key);
    }
    if removed {
        bump_cache_version();
    }
}

/// Evict least-recently-used profile entries down to `keep_cap` under memory
/// pressure (non-destructive; evicted profiles reload lazily from DB/relays).
pub fn trim_profiles_cache(keep_cap: usize) -> usize {
    let mut evicted = 0usize;
    {
        let mut cache = PROFILE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        while cache.len() > keep_cap {
            if cache.pop_lru().is_none() {
                break;
            }
            evicted += 1;
        }
    }
    if dioxus::core::Runtime::try_current().is_some() {
        use crate::stores::entity_store::EntityStoreExt;
        PROFILE_REGISTRY.resolve().trim_lru(keep_cap);
    }
    evicted
}

/// Ingest a kind-0 metadata event directly into `PROFILE_CACHE` and
/// `PROFILE_REGISTRY` (newest-wins by `event_created_at`). Called by the
/// central `event_cache::ingest_event` funnel on the Dioxus runtime.
pub fn upsert_profile_from_event(event: &Event) {
    if event.kind != Kind::Metadata {
        return;
    }
    let Ok(mut profile) = parse_profile_event(event) else {
        return;
    };
    let incoming_ts = event.created_at.as_secs();
    {
        let mut cache = PROFILE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cur) = cache.peek(&profile.pubkey)
            && let Some(cur_ts) = cur.event_created_at
        {
            if cur_ts > incoming_ts || (cur_ts == incoming_ts && *cur == profile) {
                return;
            }
            if cur_ts == incoming_ts {
                // Genuine same-second profile edit: preserve existing
                // revalidation throttle stamp instead of resetting to None.
                profile.last_revalidated_at = cur.last_revalidated_at;
            }
        }
        cache.put(profile.pubkey.clone(), profile.clone());
    }
    let pubkey = profile.pubkey.clone();
    mirror_profile_to_registry(&profile);
    PROFILE_EXHAUSTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&pubkey);
    bump_cache_version();
}

/// Shared identity core: a profile/metadata snapshot "has identity" when any
/// renderable identity field is present. Empty and whitespace-only strings
/// count as unset; lightning/custom-only data renders nothing visible.
fn identity_fields_present(
    name: &Option<String>,
    display_name: &Option<String>,
    picture: &Option<String>,
    about: &Option<String>,
    nip05: &Option<String>,
) -> bool {
    let non_empty = |v: &Option<String>| v.as_ref().is_some_and(|s| !s.trim().is_empty());
    non_empty(name)
        || non_empty(display_name)
        || non_empty(picture)
        || non_empty(about)
        || non_empty(nip05)
}

/// Whether a `Metadata` carries any renderable identity fields.
pub fn metadata_has_identity(metadata: &Metadata) -> bool {
    identity_fields_present(
        &metadata.name,
        &metadata.display_name,
        &metadata.picture,
        &metadata.about,
        &metadata.nip05,
    )
}

/// Whether a cached [`Profile`] carries any renderable identity fields.
/// Sparse entries (e.g. a stale `{}` kind 0, or a pre-rebuild snapshot from
/// the SDK database) must render *something* but never settle a lookup or
/// suppress refreshing — see the DB-tier guard in
/// `fetch_profiles_batch_native` and the sparse-hit re-enqueue in the
/// NoteCard memos.
pub fn profile_has_identity(profile: &Profile) -> bool {
    identity_fields_present(
        &profile.name,
        &profile.display_name,
        &profile.picture,
        &profile.about,
        &profile.nip05,
    )
}

/// Whether a cached or DB-resolved snapshot may SETTLE a profile lookup
/// (suppress further fetching). Two requirements:
/// - **Identity**: sparse snapshots never settle — the author's write
///   relays may hold a richer kind 0 than whatever source produced the
///   sparse copy.
/// - **Freshness**: the snapshot's staleness anchor (`needs_revalidation`)
///   must not warrant a re-check. A DB-warmed snapshot whose source event
///   predates the TTL renders immediately but stays lookup-eligible so the
///   indexers are asked once per TTL — without this, a kind 0 replaced on
///   the network while this client was away (e.g. a Ditto account
///   deletion later restored) renders stale for a full day.
pub(crate) fn snapshot_settles(profile: &Profile) -> bool {
    profile_has_identity(profile) && !profile.needs_revalidation()
}

/// Pure decision core for search-side profile cache writes.
///
/// Search/typeahead ingestion may only:
/// - fill a cache **miss** with a non-sparse result, or
/// - replace an existing entry with a **strictly newer** non-sparse one.
///
/// Anything else keeps the existing entry: search relays (nostr.wine,
/// noswhere, ditto.pub) index stale and `{}` kind 0s, and a bad write
/// poisons feeds and profile headers for the full 24h TTL — the batch
/// fetcher's cache check and `fetch_profile`/`use_author_metadata`
/// short-circuit on *any* cache hit regardless of quality.
pub fn should_cache_search_result(
    metadata: &Metadata,
    event_created_at: Option<u64>,
    existing: Option<&Profile>,
) -> bool {
    if !metadata_has_identity(metadata) {
        return false;
    }
    match (event_created_at, existing.and_then(|p| p.event_created_at)) {
        // No existing entry: fill the miss.
        (_, None) if existing.is_none() => true,
        // Existing entry with known freshness: incoming must be strictly
        // newer (ties keep the incumbent, mirroring
        // `newest_metadata_by_author`'s conservative tie handling).
        (Some(incoming), Some(existing_ts)) => incoming > existing_ts,
        // Unknown incoming freshness, or unknown incumbent freshness: never
        // overwrite what can't be proven older.
        _ => false,
    }
}

/// Pure decision core for [`upsert_profile_newest_wins`].
///
/// Unlike [`should_cache_search_result`] (search ingestion: never overwrite
/// unknown freshness), this is the freshness-authoritative fetch pipeline:
/// an undated incumbent is a stub (e.g. a NIP-05 name-only seed), so a
/// dated snapshot supersedes it.
fn incoming_replaces(incoming: Option<u64>, incumbent: Option<u64>) -> bool {
    match (incoming, incumbent) {
        (Some(incoming), Some(incumbent)) => incoming > incumbent,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// Insert a freshly fetched profile into `PROFILE_CACHE` under newest-wins
/// semantics, returning the snapshot that won. Kind 0 is replaceable, so an
/// older snapshot (e.g. an indexer's stale sparse copy) must never regress
/// the cache over a newer author-published one; ties keep the incumbent,
/// mirroring `newest_metadata_by_author`. No version bump here — callers
/// bump after their batch completes.
fn upsert_profile_newest_wins(profile: &Profile) -> Profile {
    // Scoped read: the guard must drop before `put` (`bump_cache_version`
    // documents the `AlreadyBorrowed` hazard of overlapping the two).
    let winner = {
        let mut cache = PROFILE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let incumbent = cache.peek(&profile.pubkey).cloned();
        match incumbent {
            Some(existing)
                if !incoming_replaces(profile.event_created_at, existing.event_created_at) =>
            {
                return existing;
            }
            _ => {
                cache.put(profile.pubkey.clone(), profile.clone());
                profile.clone()
            }
        }
    };
    mirror_profile_to_registry(&winner);
    winner
}

/// Guarded cache write for search/typeahead-ingested profiles. Returns
/// whether a write actually happened (skips are pure no-ops: no version
/// bump, no exhaustion-cache changes). See [`should_cache_search_result`]
/// for the rules.
pub fn cache_profile_search_result(
    pubkey: &str,
    metadata: &Metadata,
    event_created_at: Option<u64>,
) -> bool {
    let existing = PROFILE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(pubkey)
        .cloned();
    if !should_cache_search_result(metadata, event_created_at, existing.as_ref()) {
        return false;
    }
    cache_profile(pubkey, metadata, event_created_at);
    true
}

/// Stamp `last_revalidated_at` on a cached profile after a **completed**
/// revalidation check — whether it found a newer snapshot or confirmed
/// nothing newer exists (both mean the indexers were asked within this TTL
/// window). Without the stamp, `needs_revalidation` would trigger the
/// background indexer/outbox race on every profile view. Genuine fetch
/// errors must NOT stamp — the next view retries. Replacements via
/// `cache_profile` don't need this — their fresh `fetched_at` already
/// throttles.
pub fn mark_profile_revalidated(pubkey: &str) {
    mark_profiles_revalidated(std::iter::once(pubkey.to_string()));
}

/// Batch variant of [`mark_profile_revalidated`] for drain-sized sets: stamps
/// `last_revalidated_at` silently without bumping `PROFILE_CACHE_VERSION` or
/// dirtying reactive subscribers (no rendered profile fields changed).
pub fn mark_profiles_revalidated(pubkeys: impl IntoIterator<Item = String>) {
    let mut cache = PROFILE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    for pubkey in pubkeys {
        if let Some(profile) = cache.get_mut(&pubkey) {
            profile.last_revalidated_at = Some(now_utc());
        }
    }
}

/// Convert a nostr_sdk `Metadata` into a `Profile`.
/// Always returns a Profile (even with no name/display_name) so it can be
/// cached and avoid repeated fetch attempts.
pub fn metadata_to_profile(pubkey: String, metadata: &Metadata) -> Profile {
    let name = metadata
        .name
        .as_ref()
        .filter(|s| !s.is_empty())
        .cloned();
    let display_name = metadata
        .display_name
        .as_ref()
        .filter(|s| !s.is_empty())
        .cloned();
    let bot = metadata.custom.get("bot").and_then(|v| {
        if let Some(b) = v.as_bool() {
            Some(b)
        } else if let Some(s) = v.as_str() {
            match s.to_lowercase().as_str() {
                "true" | "1" | "yes" => Some(true),
                "false" | "0" | "no" => Some(false),
                _ => None,
            }
        } else {
            None
        }
    });
    let birthday = metadata.custom.get("birthday").and_then(|v| {
        if v.is_object() {
            let year = v.get("year").and_then(|y| y.as_u64()).map(|y| y as u16);
            let month = v.get("month").and_then(|m| m.as_u64()).map(|m| m as u8);
            let day = v.get("day").and_then(|d| d.as_u64()).map(|d| d as u8);
            if year.is_some() || month.is_some() || day.is_some() {
                Some(Birthday { year, month, day })
            } else {
                None
            }
        } else {
            None
        }
    });
    Profile {
        pubkey,
        name,
        display_name,
        about: metadata
            .about
            .as_ref()
            .filter(|s| !s.is_empty())
            .cloned(),
        picture: metadata
            .picture
            .as_ref()
            .filter(|s| !s.is_empty())
            .cloned(),
        banner: metadata
            .banner
            .as_ref()
            .filter(|s| !s.is_empty())
            .cloned(),
        nip05: metadata
            .nip05
            .as_ref()
            .filter(|s| !s.is_empty())
            .cloned(),
        lud16: metadata
            .lud16
            .as_ref()
            .filter(|s| !s.is_empty())
            .cloned(),
        lud06: metadata
            .lud06
            .as_ref()
            .filter(|s| !s.is_empty())
            .cloned(),
        bch_address: ["bch_address", "bch", "bitcoincash"]
            .iter()
            .find_map(|k| metadata.custom.get(*k).and_then(|v| v.as_str()))
            .and_then(|raw| nostrblue_protocol::bch_tips::normalize_cashaddr(raw).ok()),
        clink_offer: metadata
            .custom
            .get("clink_offer")
            .and_then(|v| v.as_str())
            .and_then(|raw| {
                nostrblue_protocol::clink::ClinkPointerParser::parse_offer(raw)
                    .map(|_| raw.trim().to_string())
            }),
        payment_preference: metadata
            .custom
            .get("payment_preference")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase()),
        website: metadata
            .website
            .as_ref()
            .filter(|s| !s.is_empty())
            .cloned(),
        bot,
        birthday,
        event_created_at: None,
        fetched_at: now_utc(),
        last_revalidated_at: None,
        raw_metadata_json: None,
    }
}
/// Get a profile from cache synchronously WITHOUT subscribing to `PROFILE_CACHE`.
/// For reactive UI rendering, use [`get_cached_profile_tracked`] (O(1) per-pubkey
/// subscription via `PROFILE_REGISTRY`) instead.
pub fn get_cached_profile(pubkey: &str) -> Option<Profile> {
    PROFILE_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(pubkey)
        .cloned()
}

/// Synchronously search cached profiles by display name, username, NIP-05, or
/// pubkey prefix (case-insensitive) without triggering network fetches.
pub fn search_cached_profiles(query: &str, limit: usize) -> Vec<Profile> {
    let q = query.trim().to_lowercase();
    if q.is_empty() || limit == 0 {
        return Vec::new();
    }
    let cache = PROFILE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let mut matches = Vec::new();
    for (_pk, profile) in cache.iter() {
        let hit = profile
            .display_name
            .as_deref()
            .is_some_and(|s| s.to_lowercase().contains(&q))
            || profile
                .name
                .as_deref()
                .is_some_and(|s| s.to_lowercase().contains(&q))
            || profile
                .nip05
                .as_deref()
                .is_some_and(|s| s.to_lowercase().contains(&q))
            || profile.pubkey.to_lowercase().starts_with(&q);
        if hit {
            matches.push(profile.clone());
            if matches.len() >= limit {
                break;
            }
        }
    }
    matches
}

/// Get a full `Profile` reactively with O(1) per-pubkey tracking via
/// [`PROFILE_REGISTRY`]. Re-renders ONLY when this specific pubkey's profile
/// changes (eliminating O(N×M) wakeups on `PROFILE_CACHE`).
pub fn get_cached_profile_tracked(pubkey: &str) -> Option<Profile> {
    use crate::stores::entity_store::EntityStoreExt;
    let key = pubkey.to_string();
    PROFILE_REGISTRY
        .resolve()
        .get_tracked(&key)
        .or_else(|| get_cached_profile(pubkey))
}
/// Fetch multiple profiles in a single query, delegating to the optimized
/// DB-first + indexer + outbox-rescue pipeline (`fetch_profiles_batch_native`).
pub async fn fetch_profiles_batch(
    pubkeys: Vec<String>,
) -> Result<HashMap<String, Profile>, String> {
    if pubkeys.is_empty() {
        return Ok(HashMap::new());
    }
    let parsed_pks: HashSet<PublicKey> = pubkeys
        .iter()
        .filter_map(|pk| {
            PublicKey::from_bech32(pk)
                .or_else(|_| PublicKey::from_hex(pk))
                .ok()
        })
        .collect();
    if parsed_pks.is_empty() {
        return Ok(HashMap::new());
    }
    let native = fetch_profiles_batch_native(parsed_pks).await?;
    let mut results = HashMap::with_capacity(native.len());
    for (pk, profile) in native {
        results.insert(pk.to_hex(), profile);
    }
    Ok(results)
}
/// Prefetch multiple profiles in a single batched fire-and-forget task
/// (collapsing N per-pubkey REQs into one batched REQ without blocking callers).
pub async fn prefetch_profiles(pubkeys: Vec<String>) {
    if pubkeys.is_empty() {
        return;
    }
    spawn(async move {
        let _ = fetch_profiles_batch(pubkeys).await;
    });
}
/// Optimized batch profile fetcher that works with PublicKey directly
///
/// This function is optimized to:
/// 1. Work with PublicKey natively (no string conversions)
/// 2. Use single lock for cache lookups
/// 3. Query database directly before hitting relays
/// 4. Only fetch from relays what's truly missing
pub async fn fetch_profiles_batch_native(
    pubkeys: HashSet<PublicKey>,
) -> Result<HashMap<PublicKey, Profile>, String> {
    // Attribution span: interleaves indexer/rescue fetch awaits with
    // PROFILE_CACHE writes and cache-version bumps.
    let _span = crate::platform::perf::begin("profile_fetch");
    if pubkeys.is_empty() {
        return Ok(HashMap::new());
    }
    let mut results = HashMap::new();
    // Pubkeys settled by an identity-bearing, TTL-fresh cache hit (and later
    // by identity-bearing DB/indexer/rescue snapshots). Sparse entries are
    // returned in `results` for immediate rendering but do NOT settle — they
    // stay in `missing` so the network tiers refresh them (fixes the
    // stale-sparse-snapshot-in-DB bug where author metadata never loads).
    let mut settled: HashSet<PublicKey> = HashSet::new();
    let mut missing = Vec::new();
    {
        let cache = PROFILE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        for &pk in &pubkeys {
            let pk_str = pk.to_string();
            if let Some(cached) = cache.peek(&pk_str) {
                // Surface every cache hit for immediate rendering; only
                // identity-bearing AND freshness-settled hits settle the
                // lookup (`snapshot_settles`). Identity-bearing-but-stale
                // hits (e.g. DB-warmed snapshots whose source event predates
                // the TTL) stay in `missing` so the network tiers re-check
                // the indexers once per TTL — fixes a kind 0 replaced on
                // the network while this client was away rendering stale
                // for a full day. Sparse hits behave the same as before.
                results.insert(pk, cached.clone());
                if snapshot_settles(cached) {
                    settled.insert(pk);
                    continue;
                }
            }
            missing.push(pk);
        }
    }
    if missing.is_empty() {
        return Ok(results);
    }
    log::info!("Batch fetching {} profiles (optimized path)", missing.len());
    let client = nostr_client::get_client().ok_or("Client not initialized")?;
    let filter = Filter::new()
        .kind(Kind::Metadata)
        .authors(missing.iter().copied());
    match client.database().query(filter).await {
        Ok(database_events) => {
            // The DB can hold several kind-0 versions per author (it stores
            // everything it ever ingested); fold to the newest before caching
            // so an older snapshot can't overwrite a newer one. A folded
            // snapshot that still lacks identity (e.g. the author's
            // pre-rebuild `{}` lingering in the DB) is cached and returned
            // for rendering but does NOT settle — nor does one whose
            // staleness anchor still warrants a revalidation (the DB only
            // holds what subscriptions ingested, so a kind 0 replaced on
            // the network while this client was away must be re-checked) —
            // the indexer tier below gets a chance at the fresher snapshot
            // the DB never ingested.
            for event in newest_metadata_by_author(database_events.into_iter().collect()) {
                if let Ok(profile) = parse_profile_event(&event) {
                    let pk = event.pubkey;
                    let winner = upsert_profile_newest_wins(&profile);
                    if snapshot_settles(&winner) {
                        settled.insert(pk);
                    }
                    results.insert(pk, winner);
                }
            }
        }
        Err(e) => {
            log::warn!(
                "Database batch query failed: {}, will query relays for all",
                e
            );
        }
    }
    let still_missing: Vec<PublicKey> = missing
        .into_iter()
        .filter(|pk| !settled.contains(pk))
        .collect();
    if !still_missing.is_empty() {
        log::info!(
            "Querying indexer relays for {} profiles not in database",
            still_missing.len()
        );
        // F2: run the network tiers under a soft budget (see
        // PROFILE_BATCH_NETWORK_BUDGET_MS). The block below is otherwise
        // unchanged; note it borrows `results`/`still_missing` from this
        // scope, so partial progress survives a mid-batch cancellation.
        // F2b: tier start captured for the rescue headroom guard below —
        // rescue waves that begin near budget expiry get cut mid-flight
        // (observed 2026-10-29: budget-exceeded fired during "Outbox
        // rescue: fetching metadata for 3 profiles"), wasting the wave;
        // defer them to the next drain instead.
        let tier_started = universal_time::Instant::now();
        let network_tier = async {
        let mut inserted = 0u32;
        // Pubkeys the pipeline resolved to an identity-bearing snapshot
        // (indexer or rescue). Only these settle exhaustion — a found-but-
        // sparse snapshot counts as a miss so repeatedly-sparse pubkeys
        // exhaust instead of looping, and stays rescue-eligible (the
        // author's write relays may hold a richer snapshot than the
        // indexers).
        let mut rich_hex: HashSet<String> = HashSet::new();
        // Pubkeys whose chunk ERRORED (indexers not yet connected, network
        // failure, etc.). These must NOT be marked exhausted — exhaustion is
        // only for pubkeys a *successful* fetch confirmed have no kind 0.
        // Marking an error as exhaustion would suppress retries on a cold
        // start where indexers aren't connected yet.
        let mut errored_hex: HashSet<String> = HashSet::new();
        // Chunk authors to stay well under relay truncation limits. 200
        // stays well under relay filter-item limits.
        for chunk in still_missing.chunks(200) {
            if chunk.is_empty() {
                continue;
            }
            // Fetch kind 0 (metadata) + kind 10002 (relay list) + kind 10050
            // (DM inbox) in one REQ. Indexers are profile-directory relays
            // that store exactly these kinds; we route through the dedicated
            // `fetch_events_from_indexers` helper because indexer relays are
            // DISCOVERY-only and invisible to `client.fetch_events()` (which
            // targets only READ-flagged relays).
            let filter = Filter::new()
                .kinds([Kind::Metadata, Kind::RelayList, Kind::InboxRelays])
                .authors(chunk.iter().copied());
            let mut attempt = crate::stores::relay::nip65::fetch_events_from_indexers(
                &client,
                filter.clone(),
                PROFILE_FETCH_TIMEOUT,
            )
            .await;
            if let Err(e) = &attempt
                && e.as_str() == crate::stores::relay::nip65::INDEXERS_NOT_CONNECTED_ERR {
                    // Cold start: indexers still handshaking. Instead of
                    // dropping the whole chunk on the floor, wait briefly
                    // for one to connect and retry once. On a second failure
                    // the chunk lands in the errored path below, and the
                    // INDEXERS_EVER_DOWN recovery hook in nip65 re-enqueues
                    // it the moment a relay connects.
                    if crate::stores::relay::nip65::wait_for_indexer_connected(
                        &client,
                        INDEXER_CONNECT_WAIT,
                    )
                    .await
                    {
                        attempt = crate::stores::relay::nip65::fetch_events_from_indexers(
                            &client,
                            filter,
                            PROFILE_FETCH_TIMEOUT,
                        )
                        .await;
                    }
                }
            match attempt {
                Ok(events) => {
                    // Indexers may return multiple versions per author;
                    // fold to the newest (strictly-greater created_at) before
                    // the single parse+put per author so last-write-wins
                    // caching can't regress to an older snapshot. Kind 10002 /
                    // 10050 events are partitioned out first — the fold is
                    // keyed by pubkey and would otherwise drop them.
                    let (metadata_events, other_events): (Vec<Event>, Vec<Event>) = events
                        .into_iter()
                        .partition(|event| event.kind == Kind::Metadata);
                    for event in newest_metadata_by_author(metadata_events) {
                        if let Ok(profile) = parse_profile_event(&event) {
                            let pk = event.pubkey;
                            let winner = upsert_profile_newest_wins(&profile);
                            results.insert(pk, winner.clone());
                            if profile_has_identity(&winner) {
                                rich_hex.insert(winner.pubkey.clone());
                                inserted += 1;
                            }
                        }
                    }
                    // Build the outbox coverage map from kind 10002 so
                    // future fetches can route to each author's write
                    // relays. Kind 10050 (DM inbox) is cached in the
                    // SDK database for later DM addressing.
                    for event in other_events {
                        if event.kind == Kind::RelayList {
                            crate::stores::relay::coverage::record_relay_list_from_event(&event);
                        }
                    }
                }
                Err(e) => {
                    log::warn!("Indexer batch profile fetch failed for chunk: {e}");
                    let not_connected =
                        e == crate::stores::relay::nip65::INDEXERS_NOT_CONNECTED_ERR;
                    let chunk_hex: Vec<String> =
                        chunk.iter().map(|pk| pk.to_string()).collect();
                    // Record these as errored (retryable), NOT exhausted.
                    errored_hex.extend(chunk_hex.iter().cloned());
                    if not_connected {
                        record_profile_fetch_errored(chunk_hex);
                    }
                }
            }
        }
        // Outbox rescue: indexers are not authoritative — a pubkey the
        // indexers confirmed missing (or returned only a sparse snapshot
        // for) may still publish a richer kind 0 on its own NIP-65 write
        // relays. Retry those pubkeys there via `fetch_metadata_targeted`
        // (three-tier relay resolver + ephemeral connect + targeted fetch).
        // Bounded by MAX_OUTBOX_RESCUE per batch and run concurrently at
        // OUTBOX_RESCUE_CONCURRENCY width so a sequential chain of 5-8s
        // fetches can't stall the queue drain. Errored chunks are excluded:
        // they stay retryable via the normal indexer path rather than being
        // punished here.
        let rescue_candidates: Vec<PublicKey> = still_missing
            .iter()
            .filter(|pk| {
                let hex = pk.to_string();
                !rich_hex.contains(&hex) && !errored_hex.contains(&hex)
            })
            .take(MAX_OUTBOX_RESCUE)
            .copied()
            .collect();
        // F2b: rescue headroom guard — a rescue wave needs ~one wave time
        // (OUTBOX_RESCUE_TIMEOUT up to 6s) to complete; entering with less
        // than RESCUE_HEADROOM_MS left means the F2 budget cuts it
        // mid-flight. Deferred candidates stay in `missing` (retryable)
        // because the timeout branch skips exhaustion marking.
        const RESCUE_HEADROOM_MS: u32 = 1_500;
        let rescue_budget_left =
            PROFILE_BATCH_NETWORK_BUDGET_MS.saturating_sub(tier_started.elapsed().as_millis() as u32);
        if rescue_budget_left < RESCUE_HEADROOM_MS {
            log::info!(
                "Outbox rescue deferred to next drain: only {}ms of profile budget left",
                rescue_budget_left
            );
        } else if !rescue_candidates.is_empty() {
            log::info!(
                "Outbox rescue: fetching metadata for {} profiles missing from indexers",
                rescue_candidates.len()
            );
            use futures::stream::{self, StreamExt};
            let rescued: Vec<(PublicKey, Metadata, u64)> = stream::iter(rescue_candidates)
                .map(|pk| async move {
                    let hex = pk.to_hex();
                    match nostr_client::fetch_metadata_targeted(&hex, OUTBOX_RESCUE_TIMEOUT).await {
                        Ok(Some((metadata, created_at))) => Some((pk, metadata, created_at)),
                        Ok(None) => None,
                        Err(e) => {
                            log::debug!("Outbox rescue failed for {hex}: {e}");
                            None
                        }
                    }
                })
                .buffer_unordered(OUTBOX_RESCUE_CONCURRENCY)
                .filter_map(|r| async { r })
                .collect()
                .await;
            for (pk, metadata, created_at) in rescued {
                let mut profile = metadata_to_profile(pk.to_string(), &metadata);
                profile.event_created_at = Some(created_at);
                let winner = upsert_profile_newest_wins(&profile);
                results.insert(pk, winner.clone());
                if profile_has_identity(&winner) {
                    rich_hex.insert(winner.pubkey.clone());
                    inserted += 1;
                }
            }
        }
        // Exhaustion: only identity-bearing resolutions clear a pubkey.
        // Pubkeys that completed a *successful* pipeline pass (the indexer
        // fetch did not error) yet still have no identity-bearing snapshot
        // count as misses — without this, found-but-sparse pubkeys would
        // clear their own exhaustion entry and re-fetch forever via the
        // sparse-hit re-enqueue in the NoteCard memos. Errored pubkeys stay
        // excluded so transient failures remain retryable.
        //
        // F2: on budget expiry this marking is SKIPPED — pubkeys whose
        // chunks never ran were not confirmed misses, so they must stay
        // retryable for the next drain.
        (inserted, rich_hex, errored_hex)
        };
        tokio::select! {
            _ = crate::platform::timer::sleep_ms(PROFILE_BATCH_NETWORK_BUDGET_MS) => {
                log::warn!(
                    "profile_fetch: network budget ({}ms) exceeded — returning partial results; unresolved pubkeys remain retryable",
                    PROFILE_BATCH_NETWORK_BUDGET_MS
                );
                // Chunk upserts before the cut already landed in
                // PROFILE_CACHE — paint whatever resolved.
                bump_cache_version();
            }
            (inserted, rich_hex, errored_hex) = network_tier => {
                let not_found = still_missing
                    .iter()
                    .map(|pk| pk.to_string())
                    .filter(|pk| !rich_hex.contains(pk) && !errored_hex.contains(pk));
                update_exhaustion(&rich_hex, not_found);
                // Completed network check (found or confirmed-missing;
                // errored chunks excluded): stamp the revalidation throttle
                // so entries that stopped settling above
                // (identity-bearing but stale) don't re-query the indexers
                // on every drain. No-ops for pubkeys without a cache entry
                // — those retries are governed by the exhaustion map.
                mark_profiles_revalidated(
                    still_missing
                        .iter()
                        .map(|pk| pk.to_string())
                        .filter(|pk| !errored_hex.contains(pk)),
                );
                if inserted > 0 {
                    bump_cache_version();
                }
            }
        }
    }
    Ok(results)
}

/// Safety-net sweep: re-enqueue pubkeys from the recent feed whose metadata
/// is still missing. Also clears expired entries from `PROFILE_EXHAUSTED` so
/// they become eligible for retry. A periodic post-startup sweep catches
/// profiles missed by the event-driven queue.
pub async fn sweep_profiles() {
    let feed_pubkeys = RECENT_FEED_PUBKEYS.peek().clone();
    if feed_pubkeys.is_empty() {
        return;
    }
    let mut enqueued = 0u32;
    for pk in &feed_pubkeys {
        let missing = PROFILE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .peek(pk)
            .is_none();
        if missing {
            queue_profile_request(pk.clone());
            enqueued += 1;
        }
    }
    // Clear exhausted entries whose cooldown has elapsed so they become
    // retryable for the next drain cycle.
    let now = universal_time::Instant::now();
    let expired_count = {
        let mut exh = PROFILE_EXHAUSTED.lock().unwrap_or_else(|e| e.into_inner());
        let before = exh.len();
        exh.retain(|_, (attempts, last)| {
            !(*attempts >= PROFILE_EXHAUSTED_MAX_ATTEMPTS
                && now.duration_since(*last) >= PROFILE_EXHAUSTED_COOLDOWN)
        });
        before.saturating_sub(exh.len())
    };
    if expired_count > 0 {
        log::debug!(
            "sweep_profiles: cleared {} expired exhausted entries",
            expired_count
        );
    }
    if enqueued > 0 {
        log::debug!("sweep_profiles: re-enqueued {} missing pubkeys", enqueued);
    }
}

/// Singleton latch for [`start_profile_sweep`]: the sweep task is started
/// from `warmup_profiles_from_network`, which every login re-runs, and each
/// start used to stack one more loop.
static PROFILE_SWEEP_FLIGHT: crate::stores::payto_targets_cache::SingleFlight =
    crate::stores::payto_targets_cache::SingleFlight::new();

/// Start the periodic profile sweep safety net. Called once from
/// `warmup_profiles_from_network` after the initial metadata backfill.
/// Schedule: eager at 5s/15s/30s, then every 120s. Uses `spawn_forever` so
/// it survives route changes.
///
/// A second call while the sweep is running is a no-op (the guard travels
/// into the task, so the latch is released if that task is ever dropped).
pub fn start_profile_sweep() {
    let Some(flight) = PROFILE_SWEEP_FLIGHT.acquire() else {
        log::debug!("profile sweep already running; not starting another");
        return;
    };
    crate::platform::spawn::spawn_forever_catch_unwind("profile_sweep", async move {
        let _flight = flight;
        // Eager phase: catch profiles missed during the initial load.
        for delay in [5u64, 10, 15] {
            crate::platform::timer::sleep(Duration::from_secs(delay)).await;
            sweep_profiles().await;
        }
        // Steady state: periodic safety net.
        loop {
            crate::platform::timer::sleep(Duration::from_secs(120)).await;
            sweep_profiles().await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_name_or_name_prefers_real_display_name() {
        let metadata = Metadata::new().name("alice").display_name("Alice Q");
        assert_eq!(
            display_name_or_name(&metadata),
            Some("Alice Q".to_string())
        );
    }

    #[test]
    fn display_name_or_name_falls_through_empty_display_name() {
        // Real-world shape: some clients publish `"display_name": ""`, which
        // deserializes to `Some("")` and would otherwise mask `name`.
        let metadata = Metadata::new().name("Chiefmonkey").display_name("");
        assert_eq!(
            display_name_or_name(&metadata),
            Some("Chiefmonkey".to_string())
        );
    }

    #[test]
    fn display_name_or_name_falls_through_whitespace_display_name() {
        let metadata = Metadata::new().name("bob").display_name("   ");
        assert_eq!(display_name_or_name(&metadata), Some("bob".to_string()));
    }

    #[test]
    fn display_name_or_name_returns_none_when_both_empty() {
        let metadata = Metadata::new().name("").display_name("  ");
        assert_eq!(display_name_or_name(&metadata), None);
    }

    #[test]
    fn display_name_or_name_returns_none_for_empty_metadata() {
        assert_eq!(display_name_or_name(&Metadata::new()), None);
    }

    #[test]
    fn metadata_to_profile_filters_empty_name_fields() {
        let metadata = Metadata::new().name("alice").display_name("");
        let profile = metadata_to_profile("pk".to_string(), &metadata);
        assert_eq!(profile.display_name, None);
        assert_eq!(profile.name, Some("alice".to_string()));
        // The empty display_name must not mask the name on the Profile path.
        assert_eq!(profile.get_display_name(), "alice");
        assert_eq!(profile.event_created_at, None);
    }

    fn test_profile_with(name: Option<&str>) -> Profile {
        let metadata = match name {
            Some(n) => Metadata::new().name(n),
            None => Metadata::new(),
        };
        metadata_to_profile("pk".to_string(), &metadata)
    }

    fn days_before_now(days: i64) -> DateTime<Utc> {
        now_utc() - chrono::Duration::seconds(days * 86_400)
    }

    #[test]
    fn needs_revalidation_prefers_recent_network_check() {
        let mut profile = test_profile_with(Some("alice"));
        // DB-warmed shape: data a month old, inserted now, never checked.
        profile.fetched_at = now_utc();
        profile.event_created_at = Some(days_before_now(30).timestamp() as u64);
        assert!(profile.needs_revalidation());
        // A completed check stamps `last_revalidated_at` and throttles —
        // regardless of how old the underlying data is.
        profile.last_revalidated_at = Some(now_utc());
        assert!(!profile.needs_revalidation());
        profile.last_revalidated_at = Some(days_before_now(2));
        assert!(profile.needs_revalidation());
    }

    #[test]
    fn needs_revalidation_anchors_unchecked_entries_on_event_age() {
        // DB-warmed entry: inserted moments ago, but the source event is a
        // month old — insertion time must not mask stale data.
        let mut warmed = test_profile_with(Some("alice"));
        warmed.fetched_at = now_utc();
        warmed.event_created_at = Some(days_before_now(30).timestamp() as u64);
        assert!(warmed.needs_revalidation());
        // Fresh network snapshot: event roughly now.
        warmed.event_created_at = Some(now_utc().timestamp() as u64);
        assert!(!warmed.needs_revalidation());
    }

    #[test]
    fn needs_revalidation_undated_entries_fall_back_to_fetched_at() {
        // Stubs/seeds without an event timestamp keep the classic
        // insertion-age behavior.
        let mut fresh = test_profile_with(Some("alice"));
        fresh.fetched_at = now_utc();
        assert!(!fresh.needs_revalidation());
        fresh.fetched_at = days_before_now(2);
        assert!(fresh.needs_revalidation());
    }

    #[test]
    fn mark_profile_revalidated_stamps_the_cached_entry() {
        let _lock = PROFILE_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        fn blank_runtime_app() -> Element {
            rsx! {}
        }
        let vdom = VirtualDom::new(blank_runtime_app);
        let _guard = dioxus::core::RuntimeGuard::new(vdom.runtime());
        // The single-pubkey fetch path must stamp the CACHE entry (not just
        // return the winner): an identity-bearing snapshot whose source
        // event predates the TTL stays revalidation-eligible forever until
        // a completed check lands the stamp, re-querying the indexers on
        // every `fetch_profile` call.
        let pubkey = "stamp-test-7f3a1c".to_string();
        let mut stale = test_profile_with(Some("alice"));
        stale.pubkey = pubkey.clone();
        stale.fetched_at = now_utc();
        stale.event_created_at = Some(days_before_now(30).timestamp() as u64);
        assert!(stale.needs_revalidation());
        PROFILE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .put(pubkey.clone(), stale);
        // A completed check (found-something or found-nothing) stamps:
        mark_profile_revalidated(&pubkey);
        let stamped = PROFILE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .peek(&pubkey)
            .cloned()
            .expect("cache entry present");
        assert!(stamped.last_revalidated_at.is_some());
        assert!(!stamped.needs_revalidation());
        // Unknown pubkeys are a no-op (no panic, no phantom entry).
        mark_profile_revalidated("stamp-test-unknown");
        assert!(PROFILE_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .peek("stamp-test-unknown")
            .is_none());
    }

    #[test]
    fn queue_version_moves_only_when_the_queue_length_changes() {
        // GlobalSignal reads/writes require a Dioxus runtime; a throwaway
        // VirtualDom provides one and isolates this thread's globals.
        fn blank_runtime_app() -> Element {
            rsx! {}
        }
        let vdom = VirtualDom::new(blank_runtime_app);
        let _guard = dioxus::core::RuntimeGuard::new(vdom.runtime());
        let cache_version = || *PROFILE_CACHE_VERSION.peek();
        let queue_version = || *PROFILE_QUEUE_VERSION.peek();
        assert!(PROFILE_REQUEST_QUEUE.peek().is_empty());
        let (cache0, queue0) = (cache_version(), queue_version());

        // A new pubkey grows the queue: the queue version moves once, and
        // the cache-content version stays still (an enqueue is not a cache
        // mutation; the drain keys on the queue version).
        queue_profile_request("queue-test-a".to_string());
        assert_eq!(queue_version(), queue0.wrapping_add(1));
        assert_eq!(cache_version(), cache0);
        assert!(PROFILE_REQUEST_QUEUE.peek().contains("queue-test-a"));

        // An already-pending pubkey is a no-op for both versions.
        queue_profile_request("queue-test-a".to_string());
        assert_eq!(queue_version(), queue0.wrapping_add(1));
        assert_eq!(cache_version(), cache0);

        queue_profile_request("queue-test-b".to_string());
        assert_eq!(queue_version(), queue0.wrapping_add(2));
        assert_eq!(cache_version(), cache0);

        // The drain takes the batch (length 2 → 0): one bump …
        assert_eq!(take_profile_queue().len(), 2);
        assert_eq!(queue_version(), queue0.wrapping_add(3));
        // … and an empty drain — the debounce firing behind another drain —
        // moves nothing, so a drain effect keyed on the queue version can
        // never re-trigger itself.
        assert!(take_profile_queue().is_empty());
        assert_eq!(queue_version(), queue0.wrapping_add(3));

        // A cache-content bump never touches the queue version.
        bump_cache_version();
        assert_eq!(cache_version(), cache0.wrapping_add(1));
        assert_eq!(queue_version(), queue0.wrapping_add(3));
    }

    #[test]
    fn snapshot_settles_requires_identity_and_freshness() {
        // Identity-bearing and fresh: settles.
        let mut fresh = test_profile_with(Some("alice"));
        fresh.fetched_at = now_utc();
        fresh.event_created_at = Some(now_utc().timestamp() as u64);
        assert!(snapshot_settles(&fresh));

        // Identity-bearing but stale source event (the DB-warmup stale
        // snapshot bug): renders, but must NOT settle the lookup.
        let mut stale = fresh.clone();
        stale.event_created_at = Some(days_before_now(30).timestamp() as u64);
        assert!(!snapshot_settles(&stale));

        // Sparse (no identity): never settles, even when fresh.
        let mut sparse = test_profile_with(None);
        sparse.fetched_at = now_utc();
        sparse.event_created_at = Some(now_utc().timestamp() as u64);
        assert!(!snapshot_settles(&sparse));
    }

    #[test]
    fn display_name_or_name_falls_back_to_camel_case_display_name() {
        // Profiles whose client publishes only the camelCase key: nostr_sdk
        // parks `displayName` in `custom`, leaving snake_case fields None.
        let metadata = Metadata::new().custom_field("displayName", "Camel Kid");
        assert_eq!(
            display_name_or_name(&metadata),
            Some("Camel Kid".to_string())
        );
        // A real snake_case name wins over the camelCase duplicate.
        let both = Metadata::new()
            .name("snake")
            .custom_field("displayName", "camel");
        assert_eq!(display_name_or_name(&both), Some("snake".to_string()));
        // Empty camelCase values are ignored.
        let empty_camel = Metadata::new().custom_field("displayName", "  ");
        assert_eq!(display_name_or_name(&empty_camel), None);
    }

    fn test_metadata_event(pubkey: PublicKey, created_at: u64, content: &str) -> Event {
        use nostr_sdk::prelude::*;
        Event::new(
            EventId::from_byte_array([0u8; 32]),
            pubkey,
            Timestamp::from_secs(created_at),
            Kind::Metadata,
            [],
            content.to_string(),
            Signature::from_slice(&[0u8; 64]).expect("dummy signature"),
        )
    }

    #[test]
    fn parse_profile_event_reads_camel_case_display_name_fallback() {
        let keys = PublicKey::from_hex(
            "0000000000000000000000000000000000000000000000000000000000000001",
        )
        .unwrap();
        let event = test_metadata_event(
            keys,
            1_700_000_000,
            r#"{"displayName":"Camel Kid","about":"hi"}"#,
        );
        let profile = parse_profile_event(&event).unwrap();
        assert_eq!(profile.display_name.as_deref(), Some("Camel Kid"));
        assert_eq!(profile.event_created_at, Some(1_700_000_000));
    }

    #[test]
    fn parse_profile_event_blank_content_is_wipe_not_error() {
        let keys = PublicKey::from_hex(
            "0000000000000000000000000000000000000000000000000000000000000001",
        )
        .unwrap();
        let event = test_metadata_event(keys, 1_700_000_000, "   ");
        let profile = parse_profile_event(&event).unwrap();
        assert_eq!(profile.name, None);
        assert_eq!(profile.display_name, None);
        assert_eq!(profile.picture, None);
        assert_eq!(profile.event_created_at, Some(1_700_000_000));
    }

    #[test]
    fn newest_metadata_by_author_keeps_newest_version() {
        let keys = PublicKey::from_hex(
            "0000000000000000000000000000000000000000000000000000000000000001",
        )
        .unwrap();
        // Delivery order: oldest first — the fold must still pick the newest.
        let events = vec![
            test_metadata_event(keys, 100, r#"{"name":"old"}"#),
            test_metadata_event(keys, 300, r#"{"name":"newest"}"#),
            test_metadata_event(keys, 200, r#"{"name":"mid"}"#),
        ];
        let folded = newest_metadata_by_author(events);
        assert_eq!(folded.len(), 1);
        assert_eq!(folded[0].created_at.as_secs(), 300);
        let parsed = parse_profile_event(&folded[0]).unwrap();
        assert_eq!(parsed.name.as_deref(), Some("newest"));

        // Different authors are kept separately.
        let other = PublicKey::from_hex(
            "0000000000000000000000000000000000000000000000000000000000000002",
        )
        .unwrap();
        let mixed = vec![
            test_metadata_event(keys, 100, "{}"),
            test_metadata_event(other, 500, "{}"),
        ];
        assert_eq!(newest_metadata_by_author(mixed).len(), 2);
    }

    fn rich_metadata() -> Metadata {
        Metadata::new()
            .name("alice")
            .display_name("Alice")
            .picture(::url::Url::parse("https://example.com/p.png").unwrap())
            .about("hacker")
            .nip05("alice@example.com")
    }

    #[test]
    fn metadata_has_identity_detection() {
        assert!(metadata_has_identity(&rich_metadata()));
        assert!(metadata_has_identity(&Metadata::new().name("a")));
        assert!(metadata_has_identity(&Metadata::new().picture(::url::Url::parse("https://x").unwrap())));
        // All-absent and whitespace-only are NOT identity.
        assert!(!metadata_has_identity(&Metadata::new()));
        assert!(!metadata_has_identity(
            &Metadata::new().name("   ").display_name("")
        ));
        // Lightning/custom-only metadata renders nothing visible.
        assert!(!metadata_has_identity(&Metadata::new().lud16("a@b.com")));
    }

    #[test]
    fn search_result_never_fills_with_sparse_metadata() {
        let sparse = Metadata::new(); // `{}` kind 0 from a search relay
        assert!(!should_cache_search_result(&sparse, Some(999), None));
        let lightning_only = Metadata::new().lud06("lnurl...");
        assert!(!should_cache_search_result(&lightning_only, Some(999), None));
        // Rich results DO fill misses.
        assert!(should_cache_search_result(&rich_metadata(), Some(100), None));
        assert!(should_cache_search_result(&rich_metadata(), None, None));
    }

    #[test]
    fn search_result_only_replaces_strictly_newer() {
        let mut incumbent = empty_profile("pk");
        incumbent.name = Some("current".to_string());
        incumbent.event_created_at = Some(100);

        // Older / same snapshot: keep the incumbent.
        assert!(!should_cache_search_result(&rich_metadata(), Some(50), Some(&incumbent)));
        assert!(!should_cache_search_result(&rich_metadata(), Some(100), Some(&incumbent)));
        // Strictly newer: replace.
        assert!(should_cache_search_result(&rich_metadata(), Some(101), Some(&incumbent)));
    }

    #[test]
    fn search_result_never_overwrites_unknown_freshness() {
        // Incumbent has no event_created_at: can't prove it's older → skip.
        let mut unknown_age = empty_profile("pk");
        unknown_age.name = Some("current".to_string());
        assert!(!should_cache_search_result(&rich_metadata(), Some(999), Some(&unknown_age)));
        // Incoming has no created_at (e.g. fetch_metadata): fills misses only.
        let mut dated = empty_profile("pk");
        dated.name = Some("current".to_string());
        dated.event_created_at = Some(100);
        assert!(!should_cache_search_result(&rich_metadata(), None, Some(&dated)));
    }

    #[test]
    fn search_result_sparse_never_replaces_even_when_newer() {
        let mut incumbent = empty_profile("pk");
        incumbent.name = Some("current".to_string());
        incumbent.event_created_at = Some(100);
        // A newer-but-blank snapshot (a search relay's `{}` copy) must NOT
        // blank out a rich incumbent.
        let blank = Metadata::new();
        assert!(!should_cache_search_result(&blank, Some(500), Some(&incumbent)));
    }

    #[test]
    fn profile_has_identity_detection() {
        let mut rich = empty_profile("pk");
        rich.name = Some("alice".to_string());
        assert!(profile_has_identity(&rich));

        let mut nip05_only = empty_profile("pk");
        nip05_only.nip05 = Some("alice@example.com".to_string());
        assert!(profile_has_identity(&nip05_only));

        // All-absent, whitespace-only, and lightning-only are NOT identity.
        assert!(!profile_has_identity(&empty_profile("pk")));
        let mut blank = empty_profile("pk");
        blank.name = Some("   ".to_string());
        blank.display_name = Some(String::new());
        assert!(!profile_has_identity(&blank));
        let mut lud_only = empty_profile("pk");
        lud_only.lud16 = Some("a@b.com".to_string());
        assert!(!profile_has_identity(&lud_only));
    }

    #[test]
    fn incoming_replaces_newest_wins_semantics() {
        // Strictly newer replaces.
        assert!(incoming_replaces(Some(101), Some(100)));
        // Ties and older keep the incumbent (kind 0 is replaceable).
        assert!(!incoming_replaces(Some(100), Some(100)));
        assert!(!incoming_replaces(Some(99), Some(100)));
        // Undated incumbents are stubs (e.g. NIP-05 name-only seeds) — a
        // dated snapshot supersedes them.
        assert!(incoming_replaces(Some(1), None));
        // Undated incoming never replaces (defensive; `parse_profile_event`
        // always sets `Some`).
        assert!(!incoming_replaces(None, Some(1)));
        assert!(!incoming_replaces(None, None));
    }

    #[test]
    fn upsert_profile_from_event_preserves_revalidation_on_duplicate_or_same_second_edit() {
        let _lock = PROFILE_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        use nostr::event::{EventBuilder, FinalizeEvent};
        use nostr::key::Keys;
        use nostr::types::Timestamp;

        let keys = Keys::generate();
        let pk_hex = keys.public_key().to_hex();
        let ts = Timestamp::from(1_700_000_000);
        let ev1 = EventBuilder::new(Kind::Metadata, r#"{"name":"alice"}"#)
            .custom_created_at(ts)
            .finalize(&keys)
            .unwrap();

        upsert_profile_from_event(&ev1);
        let stamp = now_utc();
        {
            let mut cache = PROFILE_CACHE.lock().unwrap();
            if let Some(entry) = cache.get_mut(&pk_hex) {
                entry.last_revalidated_at = Some(stamp);
            }
        }

        // Exact duplicate delivery must NOT reset last_revalidated_at.
        upsert_profile_from_event(&ev1);
        {
            let cache = PROFILE_CACHE.lock().unwrap();
            let entry = cache.peek(&pk_hex).expect("cached profile");
            assert_eq!(entry.last_revalidated_at, Some(stamp));
        }

        // Same-second profile edit updates fields while preserving last_revalidated_at.
        let ev2 = EventBuilder::new(Kind::Metadata, r#"{"name":"alice-updated"}"#)
            .custom_created_at(ts)
            .finalize(&keys)
            .unwrap();
        upsert_profile_from_event(&ev2);
        {
            let mut cache = PROFILE_CACHE.lock().unwrap();
            let entry = cache.peek(&pk_hex).expect("cached profile");
            assert_eq!(entry.name.as_deref(), Some("alice-updated"));
            assert_eq!(entry.last_revalidated_at, Some(stamp));
            cache.pop(&pk_hex);
        }
    }

    #[test]
    fn insert_db_warmed_profiles_mirrors_to_profile_registry() {
        let _lock = PROFILE_CACHE_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        let pk = nostr::key::Keys::generate().public_key();
        let pk_hex = pk.to_hex();
        let meta = Metadata::new()
            .display_name("Alice Warmed")
            .nip05("_@alice.example");
        let inserted = insert_db_warmed_profiles(&[(pk, meta, Some(1_700_000_123))]);
        assert_eq!(inserted, 1);

        let tracked = get_profile_tracked(&pk_hex).expect("mirrored into PROFILE_REGISTRY");
        assert_eq!(tracked.display_name.as_deref(), Some("Alice Warmed"));
        assert_eq!(tracked.nip05.as_deref(), Some("_@alice.example"));
        evict_profile(&pk_hex);
    }

    #[test]
    fn profile_lightning_destination_prefers_lud16_with_lud06_fallback() {
        let mut p = empty_profile("pk");
        assert_eq!(p.lightning_destination(), None);
        p.lud06 = Some("  lnurl1dp68gurn8ghj7um9wfmxjcm99e3k7mf0v9cxj0m385ekvcenxc6r2c35xvukxefcv5mkvv34x5ekzd3ev56nyd3hxqurzepexejxxepnxscrvwfnv9nxzcn9xq6xyefhvgcxxcmyxymnserxfq5fns  ".to_string());
        assert_eq!(
            p.lightning_destination(),
            Some("lnurl1dp68gurn8ghj7um9wfmxjcm99e3k7mf0v9cxj0m385ekvcenxc6r2c35xvukxefcv5mkvv34x5ekzd3ev56nyd3hxqurzepexejxxepnxscrvwfnv9nxzcn9xq6xyefhvgcxxcmyxymnserxfq5fns")
        );
        p.lud16 = Some("   ".to_string());
        assert!(p.lightning_destination().is_some_and(|s| s.starts_with("lnurl1")));
        p.lud16 = Some("  merchant@example.com  ".to_string());
        assert_eq!(p.lightning_destination(), Some("merchant@example.com"));
    }

    #[test]
    fn parse_profile_event_reads_payment_preference_from_tag_and_json_fallback() {
        use nostr::event::{EventBuilder, FinalizeEvent, Tag};
        use nostr::key::Keys;

        let keys = Keys::generate();

        // Tag-only Kind-0 payment_preference (no JSON field).
        let tag_only = EventBuilder::new(Kind::Metadata, r#"{"name":"merchant"}"#)
            .tags([Tag::custom("payment_preference", ["ECASH"])])
            .finalize(&keys)
            .unwrap();
        let p_tag = parse_profile_event(&tag_only).unwrap();
        assert_eq!(p_tag.payment_preference.as_deref(), Some("ecash"));
        assert_eq!(p_tag.payment_preference().as_deref(), Some("ecash"));

        // Tag overrides JSON content when both are present.
        let both = EventBuilder::new(
            Kind::Metadata,
            r#"{"name":"merchant","payment_preference":"manual"}"#,
        )
        .tags([Tag::custom("payment_preference", ["  LUD16  "])])
        .finalize(&keys)
        .unwrap();
        let p_both = parse_profile_event(&both).unwrap();
        assert_eq!(p_both.payment_preference().as_deref(), Some("lud16"));

        // Blank tag falls back to JSON content.
        let json_fallback = EventBuilder::new(
            Kind::Metadata,
            r#"{"name":"merchant","payment_preference":"Manual"}"#,
        )
        .tags([Tag::custom("payment_preference", ["   "])])
        .finalize(&keys)
        .unwrap();
        let p_json = parse_profile_event(&json_fallback).unwrap();
        assert_eq!(p_json.payment_preference().as_deref(), Some("manual"));

        // Unset when neither tag nor JSON specifies it.
        let unset = EventBuilder::new(Kind::Metadata, r#"{"name":"merchant","lud16":"m@ex.com"}"#)
            .finalize(&keys)
            .unwrap();
        let p_unset = parse_profile_event(&unset).unwrap();
        assert_eq!(p_unset.payment_preference(), None);
    }
}
