//! Debounced save infrastructure for unified preference blobs.
//!
//! One save queue per blob ([`PrefsBlob::queue`]). Each coalesces rapid
//! edits into one encrypt + publish after the slot's debounce — 2 s for the
//! main blob (a signer round-trip is expensive on NIP-07/46/55), 500 ms for
//! the Mostro blob (sync encryption, no round-trip). The queues are written
//! once, generically over the blob type.
//!
//! Both queues support a flush for:
//! - flush-on-route-leave (mounted from Layout via `use_drop`)
//! - flush-on-logout (before clearing auth state)
//!
//! ## `in_flight` ownership
//!
//! [`enqueue`] marks the queue in-flight and returns `true` exactly once, so
//! the caller starts a debounce task. Every snapshot handed out by [`take`]
//! comes with an [`InFlightGuard`] that resets the flag when dropped — on
//! normal return, early return, panic unwind or task cancellation. Only
//! the "queue empty" branch used to reset it, so a flush that found a pending
//! snapshot left the flag set for the rest of the process and no later
//! enqueue ever started a debounce task again.

use dioxus::prelude::ReadableExt;
use std::sync::{Mutex, MutexGuard};

use crate::stores::user_prefs::blob::UserPrefsBlob;
use crate::stores::user_prefs::PrefsBlob;

// ─── Debounce state ─────────────────────────────────────────────────────

/// What one slot has pending: the newest snapshot, and whether a drain owns
/// the queue.
pub(crate) struct PendingSave<T> {
    /// True while a save is in-flight. New snapshots wait in `latest`.
    in_flight: bool,
    /// Monotonic ownership generation so an older session's `InFlightGuard`
    /// dropping after a logout/reset cannot clear a newer session's claim.
    owner_gen: u64,
    /// The most recent snapshot waiting to be saved.
    latest: Option<T>,
}

impl<T> PendingSave<T> {
    /// An idle, empty queue — const, so a slot's queue can be a `static`.
    pub(crate) const fn new() -> Self {
        Self {
            in_flight: false,
            owner_gen: 0,
            latest: None,
        }
    }
}

/// A save queue pairing its synchronous state mutex with an async drain lock
/// so `debounce_and_publish`, `publish_now_with`, and `flush_slot` cannot
/// race on concurrent seal/publish calls for the same preference slot.
pub(crate) struct SaveQueue<T> {
    state: Mutex<PendingSave<T>>,
    drain_lock: tokio::sync::Mutex<()>,
}

impl<T> SaveQueue<T> {
    pub(crate) const fn new() -> Self {
        Self {
            state: Mutex::new(PendingSave::new()),
            drain_lock: tokio::sync::Mutex::const_new(()),
        }
    }

    pub(crate) async fn lock_drain(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.drain_lock.lock().await
    }
}

/// A save queue reference. The reference is `'static` because each queue is a
/// module-level static.
pub(crate) type Queue<T> = &'static SaveQueue<T>;

/// Lock a queue's synchronous state, recovering from poisoning: the critical
/// sections are tiny field writes whose invariants are trivially intact, and
/// a poisoned queue would otherwise wedge every later save for the rest of
/// the process.
fn lock<T: 'static>(queue: Queue<T>) -> MutexGuard<'static, PendingSave<T>> {
    queue.state.lock().unwrap_or_else(|e| e.into_inner())
}

/// RAII release for a queue's `in_flight` flag.
///
/// Returned directly by [`enqueue`] when the caller wins ownership of the
/// drain. Holding it for the entire lifetime of `debounce_and_publish`
/// guarantees that early returns, settle failures, session changes, panics, or
/// task cancellation always release `in_flight` (scoped to `owner_gen`).
#[must_use = "dropping the guard is what releases the queue's in_flight flag"]
pub struct InFlightGuard<T: 'static> {
    queue: Queue<T>,
    owner_gen: u64,
}

impl<T: 'static> InFlightGuard<T> {
    fn new(queue: Queue<T>, owner_gen: u64) -> Self {
        Self { queue, owner_gen }
    }
}

impl<T: 'static> Drop for InFlightGuard<T> {
    fn drop(&mut self) {
        let mut q = lock(self.queue);
        if q.owner_gen == self.owner_gen {
            q.in_flight = false;
        }
    }
}

// ─── Queue operations ───────────────────────────────────────────────────
//
// Each has a queue-keyed form (the mechanics, unit-tested with `u32`) and a
// blob-keyed form (what the rest of the module calls).

/// Store the newest snapshot and claim the drain if nobody holds it.
/// Returns `Some(guard)` if this is the first pending save (caller owns the
/// drain for the lifetime of `guard` and should start the debounce task).
fn enqueue_in<T: 'static>(queue: Queue<T>, blob: T) -> Option<InFlightGuard<T>> {
    let mut q = lock(queue);
    q.latest = Some(blob);
    if q.in_flight {
        None
    } else {
        q.in_flight = true;
        q.owner_gen = q.owner_gen.wrapping_add(1);
        Some(InFlightGuard::new(queue, q.owner_gen))
    }
}

/// Pop the next pending snapshot while holding an [`InFlightGuard`], or
/// atomically release `in_flight` under the same mutex lock if the queue is
/// empty so no concurrent enqueue can slip between the empty check and release.
fn take_with_guard_in<T: 'static>(
    guard: InFlightGuard<T>,
) -> Result<(T, InFlightGuard<T>), ()> {
    let mut q = lock(guard.queue);
    match q.latest.take() {
        Some(blob) => Ok((blob, guard)),
        None => {
            if q.owner_gen == guard.owner_gen {
                q.in_flight = false;
            }
            drop(q);
            std::mem::forget(guard);
            Err(())
        }
    }
}

/// Pop the next pending snapshot for callers that optionally own an
/// [`InFlightGuard`] (`publish_now_with`), atomically releasing `in_flight`
/// when empty only if they own the guard.
fn pop_with_optional_guard<T: 'static>(
    queue: Queue<T>,
    guard: &mut Option<InFlightGuard<T>>,
) -> Option<T> {
    let mut q = lock(queue);
    match q.latest.take() {
        Some(blob) => Some(blob),
        None => {
            if let Some(g) = guard.take() {
                if q.owner_gen == g.owner_gen {
                    q.in_flight = false;
                }
                drop(q);
                std::mem::forget(g);
            }
            None
        }
    }
}

/// Pop the latest snapshot without modifying `in_flight` (used by `flush_slot`
/// when a debounce task may still hold its guard).
fn pop_latest<T: 'static>(queue: Queue<T>) -> Option<T> {
    lock(queue).latest.take()
}

/// Force the queue back to idle (logout path). The pending snapshot is kept.
pub(crate) fn reset_queue<T: 'static>(queue: Queue<T>) {
    let mut q = lock(queue);
    q.in_flight = false;
    q.owner_gen = q.owner_gen.wrapping_add(1);
}

/// Drop any still-pending snapshot and reset the flag.
pub(crate) fn discard_queue<T: 'static>(queue: Queue<T>) {
    let mut q = lock(queue);
    q.latest = None;
    q.in_flight = false;
    q.owner_gen = q.owner_gen.wrapping_add(1);
}

/// Queue a snapshot of a blob for save. Returns `Some(guard)` if this is the
/// first pending save (caller should pass `guard` to the debounce task).
pub fn enqueue<B: PrefsBlob>(blob: B) -> Option<InFlightGuard<B>> {
    enqueue_in(B::queue(), blob)
}

/// Pop the next pending snapshot while retaining `guard`, or atomically
/// release `in_flight` and consume `guard` when empty.
pub fn take_or_release<B: PrefsBlob>(
    guard: InFlightGuard<B>,
) -> Result<(B, InFlightGuard<B>), ()> {
    take_with_guard_in(guard)
}

/// Re-insert `blob` into the slot's queue only if no newer snapshot arrived
/// while a failed publish was in flight.
pub(crate) fn requeue_if_empty_slot<B: PrefsBlob>(blob: B) {
    requeue_if_empty(B::queue(), blob);
}

/// Reset both queues' `in_flight` flags. Called after the logout flush so a
/// debounce task that exited on the "logged out" path (which keeps the flag
/// set by design — `flush_all` owns the queue then) cannot wedge the next
/// session's first save.
pub fn reset_in_flight() {
    reset_queue(UserPrefsBlob::queue());
    if let Some(port) = nostrblue_core::lifecycle::mostro_runtime_port() {
        port.reset_prefs_in_flight();
    }
}

/// Drop any still-pending snapshot in both queues and reset their flags.
///
/// Session-switch hygiene: a snapshot left in `latest` belongs to the
/// account that enqueued it, and the next enqueue is the only thing that
/// would overwrite it — a route-leave flush in the *next* session could
/// otherwise sign and publish the previous account's settings / AI keys /
/// Mostro mnemonic under the new account's key. Call after the final flush
/// of a session (logout, or a login that replaces a live session).
pub fn discard_pending() {
    discard_queue(UserPrefsBlob::queue());
    if let Some(port) = nostrblue_core::lifecycle::mostro_runtime_port() {
        port.discard_prefs_pending();
    }
}

// ─── Publish ────────────────────────────────────────────────────────────

/// Encrypt, sign and hand one blob to the publish queue. Records the event
/// id in the slot's `last_published` signal for phantom-decrypt prevention.
///
/// Refuses to overwrite remote NIP-78 state unless the initial load for this
/// slot has settled to `Loaded` or `LoadedDefaults` (never clobbering an
/// unread or failed-to-load remote preference blob with local defaults).
pub async fn publish<B: PrefsBlob>(blob: &B) -> Result<(), String> {
    let load_state = B::SLOT.load_state.peek().clone();
    if !matches!(
        load_state,
        crate::stores::ui::sidebar_store::Nip78LoadState::Loaded
            | crate::stores::ui::sidebar_store::Nip78LoadState::LoadedDefaults
    ) {
        return Err(format!(
            "Refusing to publish {} prefs before initial NIP-78 load settles (state: {:?})",
            B::SLOT.name,
            load_state
        ));
    }
    let session_gen = crate::stores::auth_store::session_generation();
    let builder = blob.seal().await?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Session changed before signing preference blob".to_string());
    }
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder).await?;
    if !crate::stores::auth_store::session_current(session_gen) {
        return Err("Session changed before enqueueing preference blob".to_string());
    }
    B::SLOT.record_published(event.id);
    // Advance monotonicity & mark the unified blob authoritative so neither
    // older relay replays nor `retry_failed_legacy_loads()` can roll back a
    // freshly published unified preference edit with a frozen legacy d-tag.
    let published_ts = event.created_at.as_secs();
    let next_ts = B::SLOT
        .event_created_at
        .peek()
        .map_or(published_ts, |prev| prev.max(published_ts));
    *B::SLOT.event_created_at.write() = Some(next_ts);
    *B::SLOT.load_state.write() = crate::stores::ui::sidebar_store::Nip78LoadState::Loaded;
    // Keep the pubkey-scoped localStorage cache fresh right after publish so
    // an immediate reload reflects our latest edit even before relays answer.
    if let Ok(pubkey) = crate::stores::nostr_client::get_cached_pubkey() {
        let cache_key = format!("{}{pubkey}", B::SLOT.cache_prefix);
        let cacheable = blob.sanitized_for_local_cache();
        if let Ok(json) = serde_json::to_string(&cacheable) {
            let _ = crate::platform::storage::set(&cache_key, &json);
        }
    }
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("user_prefs".to_string()),
        None,
        std::collections::HashMap::new(),
    )
    .await;
    Ok(())
}

// ─── Publish now ────────────────────────────────────────────────────────

/// Re-insert `blob` into `queue.latest` only if no newer snapshot arrived
/// while the failed publish was in flight.
fn requeue_if_empty<T: 'static>(queue: Queue<T>, blob: T) {
    let mut q = lock(queue);
    let _ = q.latest.get_or_insert(blob);
}

/// Queue-keyed form of [`publish_now`].
///
/// Serializes against `debounce_and_publish` and `flush_slot` via `drain_lock`
/// and drains until empty so a concurrent edit arriving mid-publish is never
/// stranded. On failure, re-inserts the failed snapshot via `get_or_insert`
/// (preserving any newer concurrent edit) only if still in the same session,
/// and breaks out of the loop instead of retrying indefinitely.
async fn publish_now_with<T: 'static>(
    queue: Queue<T>,
    blob: T,
    mut publish: impl FnMut(
        &T,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<(), String>> + '_>,
    >,
) -> Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    // Whatever was waiting is replaced: `blob` is newer by construction.
    let mut guard = enqueue_in(queue, blob);
    let _drain = queue.lock_drain().await;
    let mut last_result = Ok(());
    while let Some(next_blob) = pop_with_optional_guard(queue, &mut guard) {
        if !crate::stores::auth_store::session_current(session_gen) {
            return Err("Session changed before publishing preference blob".to_string());
        }
        let result = publish(&next_blob).await;
        if result.is_err() {
            if crate::stores::auth_store::session_current(session_gen) {
                // Keep it for the next flush (route leave, logout) ONLY while
                // still in the same account session — and never overwrite a
                // newer snapshot that arrived concurrently.
                requeue_if_empty(queue, next_blob);
            }
            return result;
        }
        last_result = result;
    }
    last_result
}

/// Publish a blob now instead of waiting out the debounce — for a change
/// the user just made explicitly (a terms acceptance, a Save button).
///
/// On a publish failure the snapshot is put back, so the next flush retries
/// it, and the error is returned to the caller.
pub async fn publish_now<B: PrefsBlob>(blob: B) -> Result<(), String> {
    publish_now_with(B::queue(), blob, |blob| Box::pin(publish(blob))).await
}

// ─── Flush (for route-leave + logout) ───────────────────────────────────

/// Flush any pending save of one blob immediately (bypassing the debounce).
///
/// Drains until the queue is empty so a snapshot enqueued while an earlier
/// one is publishing is not left behind with no debounce task owning it.
/// Refuses to pop or publish while the slot's initial NIP-78 load has not
/// settled, and re-snapshots fail-closed from live GlobalSignals before each
/// publish so a pre-load queued snapshot can never clobber freshly loaded
/// remote preferences. Publish failures are logged, not propagated: a flush
/// has no caller to report them to.
pub async fn flush_slot<B: PrefsBlob>() {
    let session_gen = crate::stores::auth_store::session_generation();
    let _drain = B::queue().lock_drain().await;
    let load_state = B::SLOT.load_state.peek().clone();
    if !matches!(
        load_state,
        crate::stores::ui::sidebar_store::Nip78LoadState::Loaded
            | crate::stores::ui::sidebar_store::Nip78LoadState::LoadedDefaults
    ) {
        log::debug!(
            "flush ({}): skipping while initial NIP-78 load is unsettled ({:?})",
            B::SLOT.name,
            load_state
        );
        return;
    }
    while pop_latest(B::queue()).is_some() {
        if !crate::stores::auth_store::session_current(session_gen) {
            break;
        }
        let fresh_blob = match B::try_snapshot() {
            Ok(b) => b,
            Err(e) => {
                log::warn!(
                    "flush ({}): fail-closed re-snapshot aborted: {e}",
                    B::SLOT.name
                );
                break;
            }
        };
        if let Err(e) = publish(&fresh_blob).await {
            log::warn!("flush ({}): publish failed: {e}", B::SLOT.name);
        }
    }
}

/// Flush both pending saves (convenience for logout).
pub async fn flush_all() {
    if let Some(port) = nostrblue_core::lifecycle::mostro_runtime_port() {
        futures::join!(flush_slot::<UserPrefsBlob>(), port.flush_prefs());
    } else {
        flush_slot::<UserPrefsBlob>().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh queue per test: leaked, so the `&'static` the mechanics take
    /// is real and no two tests share a queue.
    fn fresh_queue() -> Queue<u32> {
        Box::leak(Box::new(SaveQueue::new()))
    }

    fn in_flight(queue: Queue<u32>) -> bool {
        lock(queue).in_flight
    }

    fn pending(queue: Queue<u32>) -> Option<u32> {
        lock(queue).latest
    }

    #[test]
    fn enqueue_claims_the_drain_exactly_once() {
        let q = fresh_queue();
        let guard = enqueue_in(q, 1).expect("first enqueue claims drain");
        assert!(enqueue_in(q, 2).is_none(), "second enqueue must coalesce");
        assert!(in_flight(q));
        assert_eq!(pending(q), Some(2), "latest-wins");
        drop(guard);
        assert!(!in_flight(q), "dropping enqueue guard releases drain");
    }

    #[test]
    fn early_exit_before_take_releases_in_flight() {
        let q = fresh_queue();
        {
            let _guard = enqueue_in(q, 42).expect("first enqueue claims drain");
            assert!(in_flight(q));
            // Simulate early return (session ended / settle failed) without ever calling take.
        }
        assert!(
            !in_flight(q),
            "early exit before take must never leave the queue permanently wedged"
        );
        let _next = enqueue_in(q, 43).expect("subsequent enqueue must claim drain");
    }

    #[test]
    fn take_with_guard_releases_in_flight_when_empty_or_dropped() {
        let q = fresh_queue();
        let guard = enqueue_in(q, 7).expect("claim");

        let (blob, guard) = take_with_guard_in(guard).expect("pending snapshot");
        assert_eq!(blob, 7);
        assert_eq!(pending(q), None, "snapshot removed from the queue");
        assert!(
            in_flight(q),
            "guard held: concurrent enqueues must still coalesce"
        );

        assert!(
            take_with_guard_in(guard).is_err(),
            "empty queue releases in_flight atomically"
        );
        assert!(
            !in_flight(q),
            "a published snapshot must not leave the queue wedged"
        );
        // The next enqueue is free to start a fresh drain.
        let _next = enqueue_in(q, 8).expect("next claim");
    }

    #[test]
    fn guard_releases_in_flight_on_panic_unwind() {
        let q = fresh_queue();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let guard = enqueue_in(q, 3).expect("claim");
            let (_blob, _guard) = take_with_guard_in(guard).expect("pending snapshot");
            panic!("simulated publish failure");
        }));
        assert!(result.is_err());
        assert!(
            !in_flight(q),
            "Drop runs during unwinding, so a panic cannot wedge the queue"
        );
    }

    #[test]
    fn reset_forces_the_flag_idle_and_invalidates_old_guard() {
        let q = fresh_queue();
        let old_guard = enqueue_in(q, 1).expect("claim");
        assert!(in_flight(q));
        reset_queue(q);
        assert!(!in_flight(q));
        // The snapshot is kept — only the ownership flag is reset.
        assert_eq!(pending(q), Some(1));
        let new_guard = enqueue_in(q, 2).expect("a new drain may start");
        // Dropping the previous session's guard must NOT clear the new drain's flag.
        drop(old_guard);
        assert!(in_flight(q), "stale guard must not clobber newer owner_gen");
        drop(new_guard);
        assert!(!in_flight(q));
    }

    #[test]
    fn discard_drops_the_previous_sessions_snapshot() {
        let q = fresh_queue();
        let old_guard = enqueue_in(q, 1).expect("claim");
        // Coalesces into the in-flight drain rather than starting a second.
        assert!(enqueue_in(q, 2).is_none());
        assert_eq!(pending(q), Some(2));
        discard_queue(q);
        assert_eq!(
            pending(q),
            None,
            "stale snapshot must not survive the session"
        );
        assert!(!in_flight(q));
        let next_guard = enqueue_in(q, 3).expect("the next session starts clean");
        drop(old_guard);
        assert!(in_flight(q));
        drop(next_guard);
    }

    /// An explicit save replaces an older waiting snapshot, publishes at
    /// once, reports its own failure — and keeps the snapshot for the next
    /// flush instead of dropping a change the user just made.
    #[tokio::test]
    async fn publish_now_replaces_what_waits_and_keeps_a_failed_snapshot() {
        let q = fresh_queue();
        let _existing = enqueue_in(q, 1).expect("an older snapshot is waiting");
        drop(_existing);

        let result = publish_now_with(q, 2, |blob| {
            Box::pin(async move { Err::<(), String>(format!("signer dismissed for {blob}")) })
        })
        .await;
        assert_eq!(
            result,
            Err("signer dismissed for 2".to_string()),
            "its own failure is reported to the caller"
        );
        assert_eq!(
            pending(q),
            Some(2),
            "the newer snapshot replaced the older one, and survives the failure"
        );
        assert!(!in_flight(q), "nothing owns the queue meanwhile");

        // A successful publish sees the snapshot it was given, and leaves
        // nothing behind.
        let result = publish_now_with(q, 3, |blob| {
            Box::pin(async move {
                assert_eq!(*blob, 3);
                Ok(())
            })
        })
        .await;
        assert_eq!(result, Ok(()));
        assert_eq!(pending(q), None, "published: nothing left");
        assert!(!in_flight(q));
    }

    #[test]
    fn latest_wins_across_a_guard_lifetime() {
        let q = fresh_queue();
        let guard = enqueue_in(q, 1).expect("claim");
        let (blob, guard) = take_with_guard_in(guard).unwrap();
        assert_eq!(blob, 1);
        // An edit arriving mid-publish coalesces behind the live guard.
        assert!(enqueue_in(q, 2).is_none());
        let (blob, guard) = take_with_guard_in(guard).unwrap();
        assert_eq!(blob, 2);
        assert!(take_with_guard_in(guard).is_err());
        assert!(!in_flight(q));
    }

    #[tokio::test]
    async fn publish_now_drains_concurrent_edit_and_preserves_newer_on_error() {
        let q = fresh_queue();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_c = seen.clone();
        let result = publish_now_with(q, 1, move |blob| {
            let val = *blob;
            let seen_c = seen_c.clone();
            Box::pin(async move {
                seen_c.lock().unwrap().push(val);
                if val == 1 {
                    // Simulate a newer edit landing mid-publish.
                    let _ = enqueue_in(q, 2);
                }
                Ok(())
            })
        })
        .await;
        assert_eq!(result, Ok(()));
        assert_eq!(*seen.lock().unwrap(), vec![1, 2]);
        assert_eq!(pending(q), None);

        // On publish error, a newer edit that arrived mid-publish must NOT be
        // clobbered by the failed older snapshot, and the loop must stop.
        let err = publish_now_with(q, 10, move |blob| {
            let val = *blob;
            Box::pin(async move {
                if val == 10 {
                    let _ = enqueue_in(q, 11);
                }
                Err("transient error".to_string())
            })
        })
        .await;
        assert!(err.is_err());
        assert_eq!(pending(q), Some(11));
        assert!(!in_flight(q));
    }
}
