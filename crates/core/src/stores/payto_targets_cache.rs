//! Kind-10133 payment-target cache (NIP-A3).
//!
//! Mirrors the two-signal pattern of `WORKOUT_TEMPLATE_CACHE`: the LruCache
//! mutation does not notify subscribers, so a companion version signal is
//! bumped on every insert for consumers to re-evaluate against. Entries
//! carry a fetched-at timestamp (10-minute freshness) so revisits within a
//! session don't re-query the author's relays.
//!
//! Also hosts [`SingleFlight`], the singleton guard the background loops
//! (profile sweep, Mostro cleanup + trade monitor, offline redemption
//! watcher) use so a second login cannot double-spawn them. It lives here
//! because this is a `stores/` sibling every one of those modules can reach
//! without touching any `mod.rs`; move it to a dedicated module when one
//! exists.
use crate::utils::nips::nipa3::{self, PayToTarget};
use dioxus::prelude::*;
use lru::LruCache;
use nostr_sdk::prelude::*;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Freshness window for cached targets.
const TTL_SECS: u64 = 600;

/// Single-flight latch for a background loop that must run at most once per
/// process: a second login or a re-run of the post-login init must not
/// double-spawn it.
///
/// [`SingleFlight::acquire`] flips an `AtomicBool` idle → running and hands
/// back a guard only to the caller that won the flip; every other caller
/// gets `None` and must return without spawning. The guard releases the
/// flag when dropped — when the loop returns, or when its task is cancelled
/// or panics — so a later start works again. Move the guard into the spawned
/// task so the slot is held exactly as long as the loop runs.
///
/// An `AtomicBool` rather than a `OnceLock`: a `OnceLock` latches forever,
/// which would silently forbid a legitimate restart after logout.
#[derive(Default)]
pub struct SingleFlight {
    running: AtomicBool,
}

impl SingleFlight {
    pub const fn new() -> Self {
        Self {
            running: AtomicBool::new(false),
        }
    }

    /// Claim the slot. `Some(guard)` for the one caller that gets to run;
    /// `None` while another holder's loop is alive.
    ///
    /// The guard is built lazily on purpose: `then_some` would construct
    /// one even on the losing side, and dropping that would release the
    /// winner's slot.
    pub fn acquire(&self) -> Option<SingleFlightGuard<'_>> {
        self.running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| SingleFlightGuard(self))
    }
}

/// Proof that this caller holds a [`SingleFlight`] slot. Drop to release.
pub struct SingleFlightGuard<'a>(&'a SingleFlight);

impl Drop for SingleFlightGuard<'_> {
    fn drop(&mut self) {
        self.0.running.store(false, Ordering::Release);
    }
}

pub struct CacheEntry {
    targets: Vec<PayToTarget>,
    fetched_at: u64,
}

pub static PAYTO_TARGETS_CACHE: std::sync::LazyLock<
    std::sync::Mutex<LruCache<String, CacheEntry>>,
> = std::sync::LazyLock::new(|| {
    std::sync::Mutex::new(LruCache::new(NonZeroUsize::new(500).unwrap()))
});

/// Bumped on every cache insert (LruCache mutation alone is not reactive).
pub static PAYTO_TARGETS_VERSION: GlobalSignal<u64> = Signal::global(|| 0);

/// In-flight fetch dedup so concurrent mounts don't double-fetch. A std
/// mutex: it only guards the set membership check, and the [`InFlightGuard`]
/// has to remove the key synchronously from `Drop`.
static IN_FLIGHT: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

/// Membership token for one in-flight `fetch_targets`.
///
/// Dropping it removes the key from `IN_FLIGHT` on every exit path. The
/// previous explicit removal ran only on normal completion, so a future
/// dropped mid-await (component unmount) left the key registered forever
/// and every later `fetch_targets` for that pubkey early-returned.
struct InFlightGuard {
    key: String,
}

impl InFlightGuard {
    /// Register `key`, or `None` when a fetch for it is already running.
    fn acquire(key: &str) -> Option<Self> {
        let mut in_flight = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        if !in_flight.insert(key.to_string()) {
            return None;
        }
        Some(Self {
            key: key.to_string(),
        })
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        IN_FLIGHT
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

/// Cached targets for a hex pubkey, if fresh enough to display without a
/// refetch.
pub fn cached_targets(pubkey_hex: &str) -> Option<Vec<PayToTarget>> {
    let cache = PAYTO_TARGETS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache
        .peek(pubkey_hex)
        .filter(|entry| {
            crate::platform::timestamp::now_secs().saturating_sub(entry.fetched_at) < TTL_SECS
        })
        .map(|entry| entry.targets.clone())
}

/// Read the last-known targets regardless of freshness (for instant paint
/// while a refresh is in flight).
pub fn peek_targets(pubkey_hex: &str) -> Option<Vec<PayToTarget>> {
    let cache = PAYTO_TARGETS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    cache.peek(pubkey_hex).map(|entry| entry.targets.clone())
}

/// Fetch a user's kind-10133 payment targets (across DISCOVERY indexers and
/// gossip-routed outbox relays) and cache them. A user with no declared targets
/// is cached as an empty set; network errors leave the entry uncached so a
/// later mount can retry.
pub async fn fetch_targets(pubkey_hex: String) {
    fetch_targets_inner(pubkey_hex, false).await;
}

/// Force-refresh a user's kind-10133 payment targets from relays & DISCOVERY
/// indexers, bypassing the in-memory TTL cache.
pub async fn refresh_targets(pubkey_hex: String) {
    fetch_targets_inner(pubkey_hex, true).await;
}

async fn fetch_targets_inner(pubkey_hex: String, force_refresh: bool) {
    if !force_refresh && cached_targets(&pubkey_hex).is_some() {
        return;
    }
    // Held for the rest of the function: the in-flight marker goes away
    // when `_in_flight` drops, whether the fetch completes, errors, or the
    // future itself is dropped mid-await.
    let Some(_in_flight) = InFlightGuard::acquire(&pubkey_hex) else {
        return;
    };
    let Ok(pubkey) = PublicKey::parse(&pubkey_hex) else {
        insert(pubkey_hex, Vec::new()).await;
        return;
    };
    let filter = Filter::new()
        .kind(Kind::Custom(nipa3::KIND_PAYMENT_TARGETS))
        .author(pubkey)
        .limit(1);

    let mut events = Vec::new();
    let mut any_ok = false;

    if let Some(client) = crate::stores::nostr_client::get_client()
        && let Ok(idx) = crate::stores::relay::nip65::fetch_events_from_indexers(
            &client,
            filter.clone(),
            Duration::from_secs(4),
        )
        .await
    {
        any_ok = true;
        events.extend(idx);
    }

    match crate::stores::nostr_client::fetch_events_aggregated_outbox(
        filter,
        Duration::from_secs(10),
    )
    .await
    {
        Ok(outbox) => {
            any_ok = true;
            events.extend(outbox);
        }
        Err(e) => {
            log::debug!("Payment targets outbox fetch failed: {}", e);
        }
    }

    if any_ok {
        let targets = events
            .iter()
            .filter(|e| e.verify().is_ok())
            .max_by_key(|e| e.created_at)
            .map(nipa3::parse_payto_targets)
            .unwrap_or_default();
        insert(pubkey_hex, targets).await;
    }
}

/// Optimistically replace the cached targets for a pubkey (used after the
/// user saves their own targets, and to seed the editor).
pub async fn store_targets(pubkey_hex: String, targets: Vec<PayToTarget>) {
    insert(pubkey_hex, targets).await;
}

async fn insert(pubkey_hex: String, targets: Vec<PayToTarget>) {
    {
        let mut cache = PAYTO_TARGETS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        cache.put(
            pubkey_hex,
            CacheEntry {
                targets,
                fetched_at: crate::platform::timestamp::now_secs(),
            },
        );
    }
    PAYTO_TARGETS_VERSION.with_mut(|v| *v = v.wrapping_add(1));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;
    use std::task::{Context, Poll, Waker};

    /// `IN_FLIGHT` is process-wide and tests run in parallel: never share keys.
    fn unique_key() -> String {
        format!("pk-{}", uuid::Uuid::new_v4())
    }

    /// Poll `fut` once with no runtime. `Pending` leaves it suspended with
    /// every guard it holds still alive — the shape of a task parked on an
    /// `.await` — so dropping the box afterwards is a mid-await cancellation.
    /// (`pin!` would not do: its temporary lives to the end of the block, so
    /// dropping the `Pin` reference would not drop the future.)
    fn poll_once<F: Future>(fut: &mut std::pin::Pin<Box<F>>) -> Poll<F::Output> {
        // `Waker::noop()` is a `&'static Waker`.
        let waker = Waker::noop();
        fut.as_mut().poll(&mut Context::from_waker(waker))
    }

    #[test]
    fn future_dropped_mid_await_releases_the_in_flight_entry() {
        let key = unique_key();
        let mut fut = Box::pin(async {
            let _guard = InFlightGuard::acquire(&key).expect("first registration wins");
            std::future::pending::<()>().await;
        });
        assert!(poll_once(&mut fut).is_pending());
        // Suspended mid-await: still registered, so a concurrent mount dedups.
        assert!(
            InFlightGuard::acquire(&key).is_none(),
            "dedup holds while the fetch is suspended"
        );
        // Unmount: the task is dropped without ever completing.
        drop(fut);
        assert!(
            InFlightGuard::acquire(&key).is_some(),
            "a dropped future must release the entry (it used to be stranded forever)"
        );
    }

    #[test]
    fn in_flight_entries_are_per_key_and_released_on_drop() {
        let a = unique_key();
        let b = unique_key();
        let guard_a = InFlightGuard::acquire(&a).expect("a registers");
        assert!(InFlightGuard::acquire(&a).is_none(), "same key dedups");
        let guard_b = InFlightGuard::acquire(&b).expect("other key is independent");
        drop(guard_a);
        assert!(
            InFlightGuard::acquire(&a).is_some(),
            "released by the guard's drop"
        );
        drop(guard_b);
        assert!(InFlightGuard::acquire(&b).is_some());
    }

    #[test]
    fn second_start_is_refused_until_the_guard_releases() {
        let flight = SingleFlight::new();
        let guard = flight.acquire().expect("first start wins");
        assert!(
            flight.acquire().is_none(),
            "re-entry is a no-op while the loop runs"
        );
        drop(guard);
        assert!(flight.acquire().is_some(), "guard releases on exit");
    }

    #[test]
    fn guard_releases_when_the_loop_future_is_dropped() {
        let flight = SingleFlight::new();
        let mut fut = Box::pin(async {
            let _guard = flight.acquire().expect("first start wins");
            std::future::pending::<()>().await;
        });
        assert!(poll_once(&mut fut).is_pending());
        assert!(
            flight.acquire().is_none(),
            "the loop owns the slot while it is suspended"
        );
        // A cancelled task drops the future; the slot must come back.
        drop(fut);
        assert!(flight.acquire().is_some(), "a cancelled loop releases the slot");
    }

    #[test]
    fn concurrent_starters_have_exactly_one_winner() {
        let flight = Arc::new(SingleFlight::new());
        let starters = 8usize;
        let start = Arc::new(std::sync::Barrier::new(starters));
        let attempted = Arc::new(std::sync::Barrier::new(starters));
        let winners = Arc::new(AtomicUsize::new(0));
        let handles: Vec<_> = (0..starters)
            .map(|_| {
                let flight = Arc::clone(&flight);
                let start = Arc::clone(&start);
                let attempted = Arc::clone(&attempted);
                let winners = Arc::clone(&winners);
                std::thread::spawn(move || {
                    start.wait();
                    let guard = flight.acquire();
                    // Everyone has attempted while the winner still holds
                    // the slot, so a sequential second win is impossible.
                    attempted.wait();
                    if guard.is_some() {
                        winners.fetch_add(1, Ordering::SeqCst);
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(winners.load(Ordering::SeqCst), 1);
        assert!(flight.acquire().is_some(), "every guard was released");
    }
}
