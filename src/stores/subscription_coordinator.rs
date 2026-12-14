//! Screen-scoped coalesced subscription coordinator, holder-scoped per-relay
//! EOSE cursors, and lifecycle-aware backgrounding.
//!
//! Replaces overlapping ad-hoc fetch bursts across screens with three shared
//! `Notify`-driven coalescers:
//!
//! - [`ProfileFinder`]: refcounted visible pubkeys → 150ms coalesce →
//!   `profiles::queue_profile_request` + `drain_profile_queue`.
//! - [`EventEngagementFinder`]: refcounted visible event IDs → 200ms coalesce →
//!   `enqueue_interaction_fetch` (into `INTERACTION_REGISTRY`).
//! - [`EventRefFinder`]: refcounted quoted/referenced `EventId`s → 150ms
//!   coalesce → local DB check → single batched relay REQ →
//!   `event_cache::ingest_event`.
//!
//! Holder-scoped [`RelayCursors`] track monotonic per-(holder, relay) EOSE
//! watermarks and prune disconnected relays so re-entering a screen requests
//! `since = cursor(holder, relay)` instead of re-fetching from scratch.
//!
//! Lifecycle-aware backgrounding pauses non-essential screen coalescers after a
//! 30-second background grace period (`APP_IN_BACKGROUND`), while keeping
//! real-time DMs, MLS, Mostro, and notifications running.

use dioxus::prelude::*;
use nostr::event::EventId;
use nostr::filter::Filter;
use nostr::types::url::RelayUrl;
use std::collections::{HashMap, HashSet};
use std::hash::Hash;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};

/// Window visibility state (true when tab/app is hidden in background).
pub static APP_IN_BACKGROUND: GlobalSignal<bool> = Signal::global(|| false);

/// Background grace period before pausing non-essential screen coalescers.
pub const BACKGROUND_PAUSE_GRACE_MS: u32 = 30_000;

static SCREEN_COALESCERS_PAUSED: AtomicBool = AtomicBool::new(false);
static VISIBILITY_GEN: AtomicU64 = AtomicU64::new(0);
static COALESCER_RESUME_NOTIFY: LazyLock<tokio::sync::Notify> =
    LazyLock::new(tokio::sync::Notify::new);

/// Returns `true` when non-essential screen coalescers are paused because the
/// app has remained hidden past [`BACKGROUND_PAUSE_GRACE_MS`].
#[allow(dead_code)]
pub fn screen_coalescers_paused() -> bool {
    SCREEN_COALESCERS_PAUSED.load(Ordering::Acquire)
}

/// Wait until screen coalescers are active (returns immediately if foregrounded
/// or still within the 30-second grace period).
pub async fn wait_until_coalescers_active() {
    while SCREEN_COALESCERS_PAUSED.load(Ordering::Acquire) {
        COALESCER_RESUME_NOTIFY.notified().await;
    }
}

/// Apply an OS/browser visibility transition (`hidden = true` on background,
/// `hidden = false` on foreground). When backgrounded, non-essential screen
/// coalescers pause after [`BACKGROUND_PAUSE_GRACE_MS`]; returning to
/// foreground cancels any pending pause and resumes coalescers immediately.
pub fn set_app_visibility(hidden: bool) {
    let gen = VISIBILITY_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    if dioxus_core::Runtime::try_current().is_some() && *APP_IN_BACKGROUND.peek() != hidden {
        *APP_IN_BACKGROUND.write() = hidden;
    }
    if !hidden {
        if SCREEN_COALESCERS_PAUSED.swap(false, Ordering::SeqCst) {
            log::info!("subscription_coordinator: foregrounded, resuming screen coalescers");
        }
        COALESCER_RESUME_NOTIFY.notify_waiters();
        return;
    }
    if dioxus_core::Runtime::try_current().is_some() {
        dioxus_core::spawn_forever(async move {
            crate::platform::timer::sleep_ms(BACKGROUND_PAUSE_GRACE_MS).await;
            if VISIBILITY_GEN.load(Ordering::SeqCst) == gen {
                SCREEN_COALESCERS_PAUSED.store(true, Ordering::SeqCst);
                log::info!(
                    "subscription_coordinator: backgrounded >30s, pausing non-essential screen coalescers"
                );
            }
        });
    }
}

/// Generic refcounted coalescing set: multiple components acquiring the same
/// key share one refcount entry and trigger a single coalesced drain.
pub struct RefCountedCoalescer<K: Eq + Hash + Clone> {
    refs: Mutex<HashMap<K, usize>>,
    pending: Mutex<HashSet<K>>,
    notify: tokio::sync::Notify,
    max_batch: usize,
}

impl<K: Eq + Hash + Clone> RefCountedCoalescer<K> {
    pub fn new(max_batch: usize) -> Self {
        Self {
            refs: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashSet::new()),
            notify: tokio::sync::Notify::new(),
            max_batch: max_batch.max(1),
        }
    }

    /// Increment refcount for `key`. If newly active (0 → 1), queues `key` for
    /// the next coalesced batch and wakes the runner.
    pub fn acquire(&self, key: K) -> bool {
        let newly_active = {
            let mut refs = self.refs.lock().unwrap_or_else(|e| e.into_inner());
            let count = refs.entry(key.clone()).or_insert(0);
            *count += 1;
            *count == 1
        };
        if newly_active {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            if pending.insert(key) {
                drop(pending);
                self.notify.notify_one();
            }
        }
        newly_active
    }

    /// Decrement refcount for `key`; drops from active & pending sets at 0.
    pub fn release(&self, key: &K) -> bool {
        let removed = {
            let mut refs = self.refs.lock().unwrap_or_else(|e| e.into_inner());
            match refs.get_mut(key) {
                Some(count) if *count > 1 => {
                    *count -= 1;
                    false
                }
                Some(_) => {
                    refs.remove(key);
                    true
                }
                None => false,
            }
        };
        if removed {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(key);
        }
        removed
    }

    /// Drain up to `max_batch` pending keys (re-notifying if more remain).
    pub fn drain_batch(&self) -> Vec<K> {
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if pending.is_empty() {
            return Vec::new();
        }
        let batch: Vec<K> = pending.iter().take(self.max_batch).cloned().collect();
        for k in &batch {
            pending.remove(k);
        }
        let has_more = !pending.is_empty();
        drop(pending);
        if has_more {
            self.notify.notify_one();
        }
        batch
    }

    /// Await the next pending batch notification.
    pub async fn notified(&self) {
        self.notify.notified().await;
    }

    /// Number of currently active refcounted keys.
    #[cfg(test)]
    pub fn active_count(&self) -> usize {
        self.refs.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Clear all active and pending keys (called on account logout/reset).
    pub fn clear(&self) {
        self.refs.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

/// Shared refcounted coalescer for visible profile pubkeys.
pub static PROFILE_FINDER: LazyLock<RefCountedCoalescer<String>> =
    LazyLock::new(|| RefCountedCoalescer::new(100));

/// Shared refcounted coalescer for visible event engagement lookups.
pub static EVENT_ENGAGEMENT_FINDER: LazyLock<RefCountedCoalescer<String>> =
    LazyLock::new(|| RefCountedCoalescer::new(50));

/// Shared refcounted coalescer for quoted/referenced events (`EventId`).
pub static EVENT_REF_FINDER: LazyLock<RefCountedCoalescer<EventId>> =
    LazyLock::new(|| RefCountedCoalescer::new(50));

/// Acquire a profile key for coalesced fetching.
#[allow(dead_code)]
pub fn acquire_profile(pubkey_hex: String) {
    PROFILE_FINDER.acquire(pubkey_hex);
}

/// Release a profile key when its subscriber unmounts.
#[allow(dead_code)]
pub fn release_profile(pubkey_hex: &str) {
    PROFILE_FINDER.release(&pubkey_hex.to_string());
}

/// Acquire an event ID for coalesced engagement lookup.
#[allow(dead_code)]
pub fn acquire_event_engagement(event_id_hex: String) {
    EVENT_ENGAGEMENT_FINDER.acquire(event_id_hex);
}

/// Release an event ID from engagement tracking.
#[allow(dead_code)]
pub fn release_event_engagement(event_id_hex: &str) {
    EVENT_ENGAGEMENT_FINDER.release(&event_id_hex.to_string());
}

/// Acquire a referenced event ID for coalesced lookup into `event_cache::NOTES`.
#[allow(dead_code)]
pub fn acquire_event_ref(event_id: EventId) {
    EVENT_REF_FINDER.acquire(event_id);
}

/// Release a referenced event ID.
#[allow(dead_code)]
pub fn release_event_ref(event_id: &EventId) {
    EVENT_REF_FINDER.release(event_id);
}

/// Run the coalescer loop for [`PROFILE_FINDER`] (150ms coalesce window).
pub async fn run_profile_finder_loop() {
    loop {
        PROFILE_FINDER.notified().await;
        wait_until_coalescers_active().await;
        crate::platform::timer::sleep_ms(150).await;
        let batch = PROFILE_FINDER.drain_batch();
        if batch.is_empty() {
            continue;
        }
        for pk in batch {
            crate::stores::profiles::queue_profile_request(pk);
        }
    }
}

/// Run the coalescer loop for [`EVENT_ENGAGEMENT_FINDER`] (200ms coalesce window).
pub async fn run_engagement_finder_loop() {
    loop {
        EVENT_ENGAGEMENT_FINDER.notified().await;
        wait_until_coalescers_active().await;
        crate::platform::timer::sleep_ms(200).await;
        let batch = EVENT_ENGAGEMENT_FINDER.drain_batch();
        if batch.is_empty() {
            continue;
        }
        for id in batch {
            crate::hooks::enqueue_interaction_fetch(&id);
        }
    }
}

/// Run the coalescer loop for [`EVENT_REF_FINDER`] (150ms coalesce window).
/// Checks `event_cache::NOTES` and the local database first, then issues a
/// single batched relay REQ for any remaining missing IDs.
pub async fn run_event_ref_finder_loop() {
    loop {
        EVENT_REF_FINDER.notified().await;
        wait_until_coalescers_active().await;
        crate::platform::timer::sleep_ms(150).await;
        let batch = EVENT_REF_FINDER.drain_batch();
        if batch.is_empty() {
            continue;
        }
        let missing: Vec<EventId> = batch
            .into_iter()
            .filter(|id| crate::stores::event_cache::peek_note(id).is_none())
            .collect();
        if missing.is_empty() {
            continue;
        }
        let filter = Filter::new().ids(missing);
        if let Ok(events) = crate::stores::nostr_client::fetch(
            filter,
            crate::stores::nostr_client::FetchProfile::Ui,
        )
        .await
        {
            for event in &events {
                crate::stores::event_cache::ingest_event(event);
            }
        }
    }
}

const MAX_CURSOR_HOLDERS: usize = 64;
const MAX_RELAYS_PER_HOLDER: usize = 64;

/// Holder-scoped per-relay EOSE cursors (`holder_id -> relay_url -> eose_secs`).
///
/// Tracks monotonic timestamps per screen holder (e.g. `"home:following"`,
/// `"dm:<partner>"`, `"group:<id>"`) so re-entering a screen asks each relay
/// only for `since = cursor(holder, relay)`. Disconnected relays are pruned so
/// dead relays never pin `since` to an old timestamp.
#[derive(Clone, Debug, Default)]
pub struct RelayCursors {
    holders: HashMap<String, HashMap<RelayUrl, u64>>,
}

impl RelayCursors {
    /// Record a monotonic EOSE timestamp for `(holder_id, relay_url)`.
    pub fn record_eose(&mut self, holder_id: &str, relay_url: RelayUrl, ts_secs: u64) {
        if !self.holders.contains_key(holder_id) && self.holders.len() >= MAX_CURSOR_HOLDERS {
            if let Some(evict_key) = self.holders.keys().next().cloned() {
                self.holders.remove(&evict_key);
            }
        }
        let relays = self.holders.entry(holder_id.to_string()).or_default();
        if !relays.contains_key(&relay_url) && relays.len() >= MAX_RELAYS_PER_HOLDER {
            if let Some(oldest_url) = relays
                .iter()
                .min_by_key(|(_, &ts)| ts)
                .map(|(u, _)| u.clone())
            {
                relays.remove(&oldest_url);
            }
        }
        let entry = relays.entry(relay_url).or_insert(0);
        if ts_secs > *entry {
            *entry = ts_secs;
        }
    }

    /// Return the last recorded EOSE timestamp for `(holder_id, relay_url)`.
    pub fn cursor_for(&self, holder_id: &str, relay_url: &RelayUrl) -> Option<u64> {
        self.holders
            .get(holder_id)
            .and_then(|m| m.get(relay_url).copied())
    }

    /// Return the minimum EOSE timestamp across `connected_read_relays` for
    /// `holder_id` (useful for a shared `since` filter). Ignores disconnected
    /// relays so an offline relay never pulls `since` backward.
    pub fn min_since_for_connected(
        &self,
        holder_id: &str,
        connected_read_relays: &HashSet<RelayUrl>,
    ) -> Option<u64> {
        let relays = self.holders.get(holder_id)?;
        relays
            .iter()
            .filter(|(url, _)| connected_read_relays.contains(*url))
            .map(|(_, &ts)| ts)
            .min()
    }

    /// Remove cursors for any relay not present in `connected`.
    pub fn prune_disconnected(&mut self, connected: &HashSet<RelayUrl>) {
        self.holders.retain(|_, relays| {
            relays.retain(|url, _| connected.contains(url));
            !relays.is_empty()
        });
    }

    /// Remove all cursors for a single holder.
    #[allow(dead_code)]
    pub fn clear_holder(&mut self, holder_id: &str) {
        self.holders.remove(holder_id);
    }

    /// Clear every holder's cursors.
    pub fn clear_all(&mut self) {
        self.holders.clear();
    }
}

static RELAY_CURSORS: LazyLock<Mutex<RelayCursors>> =
    LazyLock::new(|| Mutex::new(RelayCursors::default()));

/// Record a monotonic EOSE timestamp for `(holder_id, relay_url)`.
#[allow(dead_code)]
pub fn record_holder_eose(holder_id: &str, relay_url: RelayUrl, ts_secs: u64) {
    RELAY_CURSORS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .record_eose(holder_id, relay_url, ts_secs);
}

/// Query the EOSE cursor for `(holder_id, relay_url)`.
#[allow(dead_code)]
pub fn holder_cursor(holder_id: &str, relay_url: &RelayUrl) -> Option<u64> {
    RELAY_CURSORS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cursor_for(holder_id, relay_url)
}

/// Query the minimum EOSE cursor for `holder_id` across `connected_read_relays`.
#[allow(dead_code)]
pub fn holder_min_since(
    holder_id: &str,
    connected_read_relays: &HashSet<RelayUrl>,
) -> Option<u64> {
    RELAY_CURSORS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .min_since_for_connected(holder_id, connected_read_relays)
}

/// Prune disconnected relays from all holder cursor maps.
pub fn prune_disconnected_cursors(connected: &HashSet<RelayUrl>) {
    RELAY_CURSORS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .prune_disconnected(connected);
}

/// Reset all per-account coordinator queues and cursors (called on logout).
pub fn clear_coordinator_state() {
    PROFILE_FINDER.clear();
    EVENT_ENGAGEMENT_FINDER.clear();
    EVENT_REF_FINDER.clear();
    RELAY_CURSORS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear_all();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refcounted_coalescer_dedups_and_releases_cleanly() {
        let c = RefCountedCoalescer::<String>::new(2);
        // Acquiring same key twice counts as one pending entry.
        assert!(c.acquire("pk1".to_string()));
        assert!(!c.acquire("pk1".to_string()));
        assert!(c.acquire("pk2".to_string()));
        assert!(c.acquire("pk3".to_string()));
        assert_eq!(c.active_count(), 3);

        // Release one of pk1's two holders: still active.
        assert!(!c.release(&"pk1".to_string()));
        assert_eq!(c.active_count(), 3);

        // Drain respects max_batch = 2, then remaining 1.
        let batch1 = c.drain_batch();
        assert_eq!(batch1.len(), 2);
        let batch2 = c.drain_batch();
        assert_eq!(batch2.len(), 1);
        assert!(c.drain_batch().is_empty());

        // Second release drops pk1 completely.
        assert!(c.release(&"pk1".to_string()));
        assert_eq!(c.active_count(), 2);
    }

    #[test]
    fn relay_cursors_are_monotonic_holder_scoped_and_prune_disconnected() {
        let mut cursors = RelayCursors::default();
        let r1 = RelayUrl::parse("wss://relay1.example").unwrap();
        let r2 = RelayUrl::parse("wss://relay2.example").unwrap();

        cursors.record_eose("home:following", r1.clone(), 1_000);
        // Older timestamp must not move cursor backward.
        cursors.record_eose("home:following", r1.clone(), 900);
        assert_eq!(cursors.cursor_for("home:following", &r1), Some(1_000));

        cursors.record_eose("home:following", r2.clone(), 1_200);
        cursors.record_eose("dm:alice", r1.clone(), 500);

        // Different holders stay isolated.
        assert_eq!(cursors.cursor_for("dm:alice", &r1), Some(500));

        // Scoped min_since considers only connected relays.
        let only_r2: HashSet<RelayUrl> = HashSet::from([r2.clone()]);
        assert_eq!(
            cursors.min_since_for_connected("home:following", &only_r2),
            Some(1_200)
        );
        let both: HashSet<RelayUrl> = HashSet::from([r1.clone(), r2.clone()]);
        assert_eq!(
            cursors.min_since_for_connected("home:following", &both),
            Some(1_000)
        );

        // Disconnecting r1 prunes it from every holder (and drops empty holder "dm:alice").
        cursors.prune_disconnected(&only_r2);
        assert_eq!(cursors.cursor_for("home:following", &r1), None);
        assert_eq!(cursors.cursor_for("home:following", &r2), Some(1_200));
        assert_eq!(cursors.cursor_for("dm:alice", &r1), None);
    }

    #[test]
    fn foreground_visibility_clears_paused_flag() {
        SCREEN_COALESCERS_PAUSED.store(true, Ordering::SeqCst);
        assert!(screen_coalescers_paused());
        set_app_visibility(false);
        assert!(!screen_coalescers_paused());
    }
}
