//! Debounced save infrastructure for unified preference blobs.
//!
//! Two separate queues:
//! - **Main blob**: 2 s debounce (signer round-trip is expensive on
//!   NIP-07/46/55). Coalesces rapid edits into one encrypt + publish.
//! - **Mostro blob**: 500 ms debounce (sync encryption, no signer
//!   round-trip, so we can afford a tighter window).
//!
//! Both queues support [`flush_pending`] for:
//! - flush-on-route-leave (mounted from Layout via `use_drop`)
//! - flush-on-logout (before clearing auth state)
//!
//! ## `in_flight` ownership
//!
//! `enqueue_*` marks the queue in-flight and returns `true` exactly once, so
//! the caller starts a debounce task. Every snapshot handed out by
//! `take_*` comes with an [`InFlightGuard`] that resets the flag when dropped
//! — on normal return, early return, panic unwind or task cancellation. Only
//! the "queue empty" branch used to reset it, so a flush that found a pending
//! snapshot left the flag set for the rest of the process and no later
//! enqueue ever started a debounce task again.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use dioxus::prelude::*;
use nostr::event::EventBuilder;

use crate::stores::user_prefs::blob::UserPrefsBlob;
use crate::stores::user_prefs::mostro_blob::MostroPrefsBlob;

// ─── Debounce state ─────────────────────────────────────────────────────

#[derive(Default)]
struct PendingSave<T> {
    /// True while a save is in-flight. New snapshots wait in `latest`.
    in_flight: bool,
    /// The most recent snapshot waiting to be saved.
    latest: Option<(T, String)>, // (blob, d_tag)
}

/// A save queue. `std::sync::Mutex` (not tokio's) because every critical
/// section is a handful of field writes with no `.await`, and the
/// [`InFlightGuard`] has to reset the flag synchronously from `Drop`.
type Queue<T> = Arc<Mutex<PendingSave<T>>>;

static MAIN_QUEUE: OnceLock<Queue<UserPrefsBlob>> = OnceLock::new();
static MOSTRO_QUEUE: OnceLock<Queue<MostroPrefsBlob>> = OnceLock::new();

fn main_queue() -> Queue<UserPrefsBlob> {
    MAIN_QUEUE
        .get_or_init(|| Arc::new(Mutex::new(PendingSave::default())))
        .clone()
}

fn mostro_queue() -> Queue<MostroPrefsBlob> {
    MOSTRO_QUEUE
        .get_or_init(|| Arc::new(Mutex::new(PendingSave::default())))
        .clone()
}

/// Lock a queue, recovering from poisoning: the critical sections are tiny
/// field writes whose invariants are trivially intact, and a poisoned queue
/// would otherwise wedge every later save for the rest of the process.
fn lock<T>(queue: &Queue<T>) -> std::sync::MutexGuard<'_, PendingSave<T>> {
    queue.lock().unwrap_or_else(|e| e.into_inner())
}

/// RAII release for a queue's `in_flight` flag.
///
/// Handed out by [`take_main`] / [`take_mostro`] together with a snapshot.
/// Dropping it — normal return, early return, panic unwind, or the task
/// being cancelled mid-publish — resets `in_flight`, so the next enqueue
/// can start a fresh debounce task.
#[must_use = "dropping the guard is what releases the queue's in_flight flag"]
pub struct InFlightGuard<T> {
    queue: Queue<T>,
}

impl<T> InFlightGuard<T> {
    fn new(queue: Queue<T>) -> Self {
        Self { queue }
    }
}

impl<T> Drop for InFlightGuard<T> {
    fn drop(&mut self) {
        lock(&self.queue).in_flight = false;
    }
}

/// Debounce delay for the main blob (async signer encrypt).
pub const MAIN_DEBOUNCE: Duration = Duration::from_millis(2000);
/// Debounce delay for the Mostro blob (sync encrypt).
pub const MOSTRO_DEBOUNCE: Duration = Duration::from_millis(500);

// ─── Queue operations ───────────────────────────────────────────────────

/// Store the newest snapshot and claim the drain if nobody holds it.
/// Returns `true` if this is the first pending save (caller should start
/// the debounce timer).
fn enqueue<T>(queue: &Queue<T>, blob: T, d_tag: &str) -> bool {
    let mut q = lock(queue);
    q.latest = Some((blob, d_tag.to_string()));
    if q.in_flight {
        false
    } else {
        q.in_flight = true;
        true
    }
}

/// Take the next pending snapshot, or clear `in_flight` if none.
///
/// The snapshot comes with an [`InFlightGuard`]: hold it while publishing
/// so concurrent enqueues coalesce into `latest` instead of starting a
/// second drain; it releases the queue when dropped.
fn take<T>(queue: &Queue<T>) -> Option<(T, InFlightGuard<T>)> {
    let mut q = lock(queue);
    match q.latest.take() {
        Some((blob, _)) => Some((blob, InFlightGuard::new(queue.clone()))),
        None => {
            q.in_flight = false;
            None
        }
    }
}

/// Force both queues back to idle (logout path).
fn reset<T>(queue: &Queue<T>) {
    lock(queue).in_flight = false;
}

/// Enqueue a snapshot of the main blob for save. Returns `true` if this
/// is the first pending save (caller should start the debounce timer).
pub async fn enqueue_main(blob: UserPrefsBlob) -> bool {
    enqueue(&main_queue(), blob, crate::stores::user_prefs::PREFS_D_TAG)
}

/// Enqueue a snapshot of the Mostro blob for save.
pub async fn enqueue_mostro(blob: MostroPrefsBlob) -> bool {
    enqueue(
        &mostro_queue(),
        blob,
        crate::stores::user_prefs::MOSTRO_PREFS_D_TAG,
    )
}

/// Take the next pending main blob snapshot, or clear `in_flight` if none.
/// Hold the returned guard for as long as the snapshot is being published.
pub async fn take_main() -> Option<(UserPrefsBlob, InFlightGuard<UserPrefsBlob>)> {
    take(&main_queue())
}

/// Take the next pending Mostro blob snapshot, or clear `in_flight` if none.
/// Hold the returned guard for as long as the snapshot is being published.
pub async fn take_mostro() -> Option<(MostroPrefsBlob, InFlightGuard<MostroPrefsBlob>)> {
    take(&mostro_queue())
}

/// Reset both queues' `in_flight` flags. Called after the logout flush so a
/// debounce task that exited on the "logged out" path (which keeps the flag
/// set by design — `flush_all` owns the queue then) cannot wedge the next
/// session's first save.
pub fn reset_in_flight() {
    reset(&main_queue());
    reset(&mostro_queue());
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
    discard(&main_queue());
    discard(&mostro_queue());
}

fn discard<T>(queue: &Queue<T>) {
    let mut q = lock(queue);
    q.latest = None;
    q.in_flight = false;
}

// ─── Publish helpers ────────────────────────────────────────────────────

/// Serialize, encrypt (main signer), sign, and enqueue the main blob.
/// Also updates `LAST_PUBLISHED_EVENT_ID` for phantom-decrypt prevention.
pub async fn publish_main(blob: &UserPrefsBlob) -> Result<(), String> {
    let builder = crate::stores::user_prefs::encrypt::build_encrypted_signer_event_builder(
        crate::stores::user_prefs::PREFS_D_TAG,
        blob,
    )
    .await?;
    publish_and_track(builder, &crate::stores::user_prefs::LAST_PUBLISHED_EVENT_ID).await
}

/// Serialize, encrypt (Mostro key), sign, and enqueue the Mostro blob.
pub async fn publish_mostro(blob: &MostroPrefsBlob) -> Result<(), String> {
    let builder = crate::stores::user_prefs::encrypt::build_encrypted_mostro_event_builder(
        crate::stores::user_prefs::MOSTRO_PREFS_D_TAG,
        blob,
    )?;
    publish_and_track(
        builder,
        &crate::stores::user_prefs::LAST_PUBLISHED_MOSTRO_EVENT_ID,
    )
    .await
}

/// Sign an event builder via the publish queue and record the event id
/// in the provided `last_published` signal for phantom-decrypt prevention.
async fn publish_and_track(
    builder: EventBuilder,
    last_published: &GlobalSignal<Option<nostr::event::EventId>>,
) -> Result<(), String> {
    let event = crate::stores::publish_queue::signing::sign_event_builder(builder).await?;
    *last_published.write() = Some(event.id);
    crate::stores::publish_queue::enqueue(
        event,
        crate::stores::publish_queue::types::QueueEventType::Other("user_prefs".to_string()),
        None,
        std::collections::HashMap::new(),
    )
    .await;
    Ok(())
}

// ─── Flush (for route-leave + logout) ───────────────────────────────────

/// Flush any pending main blob save immediately (bypassing the debounce).
///
/// Drains until the queue is empty so a snapshot enqueued while an earlier
/// one is publishing is not left behind with no debounce task owning it.
pub async fn flush_main() {
    while let Some((blob, _in_flight)) = take_main().await {
        if let Err(e) = publish_main(&blob).await {
            log::warn!("flush_main: publish failed: {e}");
        }
    }
}

/// Flush any pending Mostro blob save immediately.
pub async fn flush_mostro() {
    while let Some((blob, _in_flight)) = take_mostro().await {
        if let Err(e) = publish_mostro(&blob).await {
            log::warn!("flush_mostro: publish failed: {e}");
        }
    }
}

/// Flush both pending saves (convenience for logout).
pub async fn flush_all() {
    let ((), ()) = tokio::join!(flush_main(), flush_mostro());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh_queue() -> Queue<u32> {
        Arc::new(Mutex::new(PendingSave::default()))
    }

    fn in_flight(queue: &Queue<u32>) -> bool {
        lock(queue).in_flight
    }

    fn pending(queue: &Queue<u32>) -> Option<u32> {
        lock(queue).latest.as_ref().map(|(blob, _)| *blob)
    }

    #[test]
    fn enqueue_claims_the_drain_exactly_once() {
        let q = fresh_queue();
        assert!(enqueue(&q, 1, "d"));
        assert!(!enqueue(&q, 2, "d"), "second enqueue must coalesce");
        assert!(in_flight(&q));
        assert_eq!(pending(&q), Some(2), "latest-wins");
    }

    #[test]
    fn take_returning_some_releases_in_flight_when_guard_drops() {
        let q = fresh_queue();
        assert!(enqueue(&q, 7, "d"));

        let (blob, guard) = take(&q).expect("pending snapshot");
        assert_eq!(blob, 7);
        assert_eq!(pending(&q), None, "snapshot removed from the queue");
        assert!(
            in_flight(&q),
            "guard held: concurrent enqueues must still coalesce"
        );

        drop(guard);
        assert!(
            !in_flight(&q),
            "a published snapshot must not leave the queue wedged"
        );
        // The next enqueue is free to start a fresh drain.
        assert!(enqueue(&q, 8, "d"));
    }

    #[test]
    fn take_on_empty_queue_clears_in_flight() {
        let q = fresh_queue();
        assert!(enqueue(&q, 1, "d"));
        let (_blob, guard) = take(&q).unwrap();
        assert!(in_flight(&q));
        assert!(take(&q).is_none(), "queue is empty");
        assert!(
            !in_flight(&q),
            "the empty branch releases the drain without waiting for the guard"
        );
        drop(guard);
        assert!(enqueue(&q, 2, "d"), "a new drain may start");
    }

    #[test]
    fn guard_releases_in_flight_on_panic_unwind() {
        let q = fresh_queue();
        assert!(enqueue(&q, 3, "d"));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (_blob, _guard) = take(&q).expect("pending snapshot");
            panic!("simulated publish failure");
        }));
        assert!(result.is_err());
        assert!(
            !in_flight(&q),
            "Drop runs during unwinding, so a panic cannot wedge the queue"
        );
    }

    #[test]
    fn reset_forces_both_flags_idle() {
        let q = fresh_queue();
        assert!(enqueue(&q, 1, "d"));
        assert!(in_flight(&q));
        reset(&q);
        assert!(!in_flight(&q));
        // The snapshot is kept — only the ownership flag is reset.
        assert_eq!(pending(&q), Some(1));
        assert!(enqueue(&q, 2, "d"), "a new drain may start");
    }

    #[test]
    fn discard_drops_the_previous_sessions_snapshot() {
        let q = fresh_queue();
        assert!(enqueue(&q, 1, "d"));
        // Coalesces into the in-flight drain rather than starting a second.
        assert!(!enqueue(&q, 2, "d"));
        assert_eq!(pending(&q), Some(2));
        discard(&q);
        assert_eq!(
            pending(&q),
            None,
            "stale snapshot must not survive the session"
        );
        assert!(!in_flight(&q));
        assert!(take(&q).is_none());
        assert!(enqueue(&q, 3, "d"), "the next session starts clean");
    }

    #[test]
    fn latest_wins_across_a_guard_lifetime() {
        let q = fresh_queue();
        assert!(enqueue(&q, 1, "d"));
        let (blob, guard) = take(&q).unwrap();
        assert_eq!(blob, 1);
        // An edit arriving mid-publish coalesces behind the live guard.
        assert!(!enqueue(&q, 2, "d"));
        drop(guard);
        let (blob, guard) = take(&q).unwrap();
        assert_eq!(blob, 2);
        drop(guard);
        assert!(take(&q).is_none());
    }
}
