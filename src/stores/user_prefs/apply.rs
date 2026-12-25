//! Apply a remote blob to local GlobalSignals with three-layer change
//! suppression:
//!
//! 1. **Event-id dedup**: skip entirely if the event id matches the
//!    last-applied id (prevents redundant decrypt + apply when the same
//!    event arrives via multiple paths — bootstrap + subscription + echo).
//! 2. **Phantom-decrypt prevention**: skip decrypt when the event id
//!    matches `LAST_PUBLISHED_EVENT_ID` (our own just-published event
//!    echoing back via the persistent subscription — would cause a phantom
//!    signer prompt on NIP-07/46/55).
//! 3. **Per-field diff**: the caller's `apply_fn` writes to individual
//!    GlobalSignals; the diff is done at the signal level (each signal's
//!    subscribers are only notified if the value actually changes).
//!
//! All apply operations are guarded by a `tokio::sync::Mutex<()>` to close
//! the bootstrap race explicitly (it can otherwise be won by the fast path
//! while the relay fetch is still in flight).

use std::sync::OnceLock;

use dioxus::prelude::*;
use nostr::event::EventId;
use tokio::sync::Mutex;

use crate::stores::user_prefs::{BlobSlot, Nip78LoadState};

/// Mutex guarding the decrypt → apply critical section.
static APPLY_MUTEX: OnceLock<Mutex<()>> = OnceLock::new();

fn apply_mutex() -> &'static Mutex<()> {
    APPLY_MUTEX.get_or_init(|| Mutex::new(()))
}

/// Source of a blob application — used for logging and cache decisions.
#[derive(Clone, Debug, PartialEq)]
pub enum BlobSource {
    /// localStorage cache bootstrap (instant UI, may be stale).
    Cache,
    /// Relay fetch result (authoritative for replaceable events).
    Relay,
    /// Live subscription delivery (cross-device realtime sync).
    LiveSubscription,
}

/// Guard struct returned by [`check_and_lock`] — ensures the dedup,
/// self-echo, and monotonicity checks all happen under `APPLY_MUTEX`.
pub struct ApplyGuard {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    event_id: EventId,
    event_ts: u64,
}

/// Acquire `APPLY_MUTEX` first, then check event-id dedup, self-published
/// phantom-decrypt prevention (16-entry ring buffer), and timestamp
/// monotonicity inside the critical section to eliminate TOCTOU races.
///
/// Returns `None` if the event should be skipped.
/// Returns `Some(guard)` if the event should be decrypted and applied.
pub async fn check_and_lock(
    event_id: EventId,
    event_ts: u64,
    source: BlobSource,
    slot: &BlobSlot,
) -> Option<ApplyGuard> {
    let guard = apply_mutex().lock().await;

    // Layer 1: event-id dedup (same event arriving via multiple paths).
    if slot.event_id.peek().as_ref() == Some(&event_id) {
        log::debug!(
            "apply_blob ({}): skipping duplicate event {event_id} (already applied)",
            slot.name
        );
        return None;
    }

    // Layer 2: phantom-decrypt prevention (any of our last 16 self-published
    // events echoing back via subscription — handles rapid/same-second edits).
    if source == BlobSource::LiveSubscription && slot.was_recently_published(&event_id) {
        log::debug!(
            "apply_blob ({}): skipping self-published event {event_id} \
             (phantom-decrypt prevention)",
            slot.name
        );
        return None;
    }

    // Layer 3: timestamp monotonicity across both Relay and LiveSubscription
    // so stale relay replays or lagging initial fetches never roll back newer
    // local/live preference edits.
    if let Some(prev_ts) = *slot.event_created_at.peek()
        && event_ts < prev_ts
    {
        log::debug!(
            "apply_blob ({}): skipping older event {event_id} (ts={event_ts} < prev={prev_ts})",
            slot.name
        );
        return None;
    }

    Some(ApplyGuard {
        _guard: guard,
        event_id,
        event_ts,
    })
}

/// Mark a blob as successfully applied — update the last-applied event-id,
/// monotonic `created_at` watermark, and load-state while still holding the
/// apply mutex.
pub fn mark_applied(guard: ApplyGuard, slot: &BlobSlot) {
    *slot.event_id.write() = Some(guard.event_id);
    let next_ts = slot
        .event_created_at
        .peek()
        .map_or(guard.event_ts, |prev| prev.max(guard.event_ts));
    *slot.event_created_at.write() = Some(next_ts);
    *slot.load_state.write() = Nip78LoadState::Loaded;
}

/// Mark the load as failed (network error, parse error, etc.).
pub fn mark_failed(
    error: impl Into<String>,
    state: &GlobalSignal<Nip78LoadState>,
) {
    let msg = error.into();
    log::warn!("NIP-78 load failed: {msg}");
    *state.write() = Nip78LoadState::Failed(msg);
}
