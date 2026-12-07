//! Sidecar save + persistent subscription for unified preference blobs.
//!
//! ## Write migration (sidecar)
//!
//! Each existing per-store save function publishes its legacy d-tag event
//! (backward compat for pre-upgrade clients) — or used to. Additionally, it
//! calls [`enqueue_main_from_signals`] or [`enqueue_mostro_from_signals`],
//! which snapshots the current GlobalSignals into a unified blob and
//! enqueues it for debounced publish.
//!
//! The debounce processor ([`enqueue_from_signals`] starts it) runs a
//! background task that coalesces rapid edits and publishes the unified
//! blob after a 2 s (main) or 500 ms (Mostro) quiet period.
//!
//! ## Persistent subscription (live cross-device sync)
//!
//! [`start_subscriptions`] subscribes to both d-tags on the user's NIP-65
//! outbox relays. When a new event arrives (from another device), it is
//! decrypted and applied to the existing GlobalSignals. Self-published
//! events are skipped via the slot's `last_published` signal to prevent
//! phantom-decrypt prompts on NIP-07/46/55, and already-applied event ids
//! are skipped so the relay's replay at subscription open is a no-op. Wired
//! into `auth_store::run_post_login_init` / `logout` via
//! [`start_subscriptions`] / [`stop_subscriptions`].

use std::sync::{Arc, Mutex};
use std::time::Duration;

use dioxus::prelude::*;

use crate::stores::relay::wait_for_user_relays;
use crate::stores::ui::sidebar_store::Nip78LoadState;
use crate::stores::user_prefs::apply::{check_and_lock, mark_applied, BlobSource};
use crate::stores::user_prefs::blob::UserPrefsBlob;
use crate::stores::user_prefs::mostro_blob::MostroPrefsBlob;
use crate::stores::user_prefs::save;
use crate::stores::user_prefs::PrefsBlob;

/// How long a subscription waits for the user's NIP-65 relays to join the pool.
const RELAY_GATE: Duration = Duration::from_secs(5);

// ─── Version-watcher gate ───────────────────────────────────────────────

/// Whether a version-watcher effect (the app-shell effects that persist the
/// Mostro creation ledger / mnemonic into the unified blobs) may snapshot
/// and enqueue.
///
/// Those watchers fire on boot-time bumps and on bumps that land while the
/// unified blob is still loading. Snapshotting then publishes the EMPTY
/// pre-load signals over the user's remote blob. Only a `Loaded` state proves
/// the signals hold the remote blob; `LoadedDefaults` and `Failed` are
/// deliberately excluded because both can be produced by a fetch that gave
/// up before the relay holding the blob answered.
pub fn version_watcher_allowed(
    version: u64,
    authenticated: bool,
    state: &Nip78LoadState,
    which: &str,
) -> bool {
    if version == 0 {
        log::debug!("user_prefs watcher: {which} skipped (version 0, nothing changed)");
        return false;
    }
    if !authenticated {
        log::debug!("user_prefs watcher: {which} skipped (not authenticated)");
        return false;
    }
    if !matches!(state, Nip78LoadState::Loaded) {
        log::debug!("user_prefs watcher: {which} skipped (blob load state {state:?}, not Loaded)");
        return false;
    }
    true
}

// ─── Sidecar enqueue (call from per-store save sites) ───────────────────

/// Enqueue a save of one blob, snapshotted from the current GlobalSignals.
/// Call this after any change to a preference that the blob persists.
pub async fn enqueue_from_signals<B: PrefsBlob>() {
    let should_start = save::enqueue::<B>(B::snapshot());
    if should_start {
        // `spawn_forever_catch_unwind`, never a scope-bound spawn: the
        // debounce timer has to survive route changes (the caller's scope
        // may be a route component that unmounts before the debounce
        // fires).
        crate::platform::spawn::spawn_forever_catch_unwind(
            B::SLOT.debounce_task,
            debounce_and_publish::<B>(),
        );
    }
}

/// Enqueue a main blob save (`nostr.blue/prefs`) from current GlobalSignals.
pub async fn enqueue_main_from_signals() {
    enqueue_from_signals::<UserPrefsBlob>().await
}

/// Enqueue a Mostro blob save (`nostr.blue/p2p`) from current GlobalSignals.
pub async fn enqueue_mostro_from_signals() {
    enqueue_from_signals::<MostroPrefsBlob>().await
}

/// Publish the main blob (`nostr.blue/prefs`) now, snapshotted from the
/// current GlobalSignals — for a change that must not wait out the debounce.
/// See [`save::publish_now`] for the failure behavior.
pub async fn publish_main_now() -> Result<(), String> {
    save::publish_now(UserPrefsBlob::snapshot()).await
}

/// [`publish_main_now`] for the Mostro blob (`nostr.blue/p2p`).
pub async fn publish_mostro_now() -> Result<(), String> {
    save::publish_now(MostroPrefsBlob::snapshot()).await
}

/// Debounce + publish drain loop for one blob.
///
/// Drains until the queue is empty (which resets `in_flight`, allowing the
/// next enqueue to spawn a fresh task — previously the task exited after the
/// first successful publish while `in_flight` stayed true, wedging all later
/// saves until the next logout flush).
///
/// Before each publish, holds the snapshot until the main signer attaches
/// (`HAS_SIGNER`). The Mostro blob is encrypted with the local Mostro key
/// but *signed* via the main signer (`publish_queue::signing`), so signing
/// pre-login always failed with "No signer available" and — worse —
/// `take` had already removed the snapshot, silently dropping the save.
/// While waiting, newer enqueues overwrite `latest` (latest-wins coalescing
/// is preserved). `flush_all` at logout remains the explicit bypass.
async fn debounce_and_publish<B: PrefsBlob>() {
    let name = B::SLOT.name;
    loop {
        crate::platform::timer::sleep(B::SLOT.debounce).await;
        if !wait_for_signer_before_publish(name).await {
            return; // Logged out: flush_all (or nothing) owns the queue now.
        }
        if let Some((blob, _in_flight)) = save::take::<B>() {
            if let Err(e) = save::publish(&blob).await {
                log::warn!("user_prefs sidecar: {name} publish failed: {e}");
            }
        } else {
            return; // Queue empty — reset in_flight and let the next enqueue spawn.
        }
    }
}

/// Hold until the main signer attaches, in bounded 10s windows (mostro
/// restore-loop convention: re-poll rather than hard give-up). Returns false
/// once the user is no longer authenticated (logout) so the caller exits
/// without dropping the snapshot.
async fn wait_for_signer_before_publish(which: &str) -> bool {
    loop {
        if crate::stores::nostr_client::wait_for_signer(
            Duration::from_secs(10),
            &format!("user_prefs sidecar ({which}) publish"),
        )
        .await
        {
            return true;
        }
        if !crate::stores::auth_store::is_authenticated() {
            log::debug!("user_prefs sidecar: {which} publish aborted — logged out");
            return false;
        }
    }
}

// ─── Flush (for route-leave + logout) ───────────────────────────────────

/// Flush both pending saves immediately (bypassing the debounce).
/// Call from Layout's use_drop (route-leave) and from logout().
///
/// Also resets both queues' `in_flight` flags: a debounce task that exited
/// via the logged-out path leaves the flag set by design, and the flush
/// path has no drain loop to clear it — without the reset the next
/// session's first enqueue would never start a debounce task.
pub async fn flush_all() {
    save::flush_all().await;
    save::reset_in_flight();
}

// ─── Persistent subscription ────────────────────────────────────────────

/// Start persistent subscriptions for live cross-device sync.
///
/// Subscribes to both `nostr.blue/prefs` and `nostr.blue/p2p` on the user's
/// NIP-65 outbox relays. Events from other devices are decrypted and applied.
///
/// Called from `run_post_login_init` once the initial load has completed.
/// A restart (re-login over a live session) must call [`stop_subscriptions`]
/// first: the guards here keep an existing subscription, and that one is
/// bound to the previous session's client.
pub async fn start_subscriptions() {
    start_slot_subscription::<UserPrefsBlob>().await;
    start_slot_subscription::<MostroPrefsBlob>().await;
}

/// Stop both persistent subscriptions. Call from `logout()` and before a
/// re-login's [`start_subscriptions`]. Idempotent.
pub async fn stop_subscriptions() {
    stop_slot_subscription::<UserPrefsBlob>().await;
    stop_slot_subscription::<MostroPrefsBlob>().await;
}

async fn start_slot_subscription<B: PrefsBlob>() {
    if !crate::stores::auth_store::is_authenticated() {
        return;
    }
    let slot = B::SLOT;
    if slot.subscription.read().is_some() {
        return; // already running
    }
    let pubkey = match crate::stores::nostr_client::get_cached_pubkey() {
        Ok(pk) => pk,
        Err(_) => return,
    };
    let client = match crate::stores::nostr_client::get_client() {
        Some(c) => c,
        None => return,
    };
    wait_for_user_relays(
        RELAY_GATE,
        &format!("user_prefs::start_{}_subscription", slot.name),
    )
    .await;
    let filter = nostr::filter::Filter::new()
        .author(pubkey)
        .kind(nostr::event::Kind::from(30078))
        .identifier(slot.d_tag)
        .limit(1);
    match crate::stores::subscription_manager::spawn_subscription_forever(
        client,
        crate::stores::subscription_manager::SubTarget::Auto(filter),
        None, // stay open indefinitely
        // App-lifetime listener: no stale check (stop_subscriptions owns
        // the lifecycle).
        #[allow(clippy::arc_with_non_send_sync)]
        Arc::new(Mutex::new(Box::new(|| false))),
        #[allow(clippy::arc_with_non_send_sync)]
        Arc::new(Mutex::new(Box::new(
            move |event: &nostr::event::Event| apply_live_event::<B>(event),
        ))),
    )
    .await
    {
        Ok(sub) => {
            *slot.subscription.write() = Some(sub);
            log::info!("user_prefs: live subscription started ({})", slot.name);
        }
        Err(e) => {
            log::warn!("user_prefs: failed to start {} subscription: {e}", slot.name);
        }
    }
}

/// Decrypt + apply a live event of one slot.
///
/// Goes through `apply::check_and_lock` — event-id dedup, phantom-self skip
/// and the apply mutex — exactly like the bootstrap load. Without the dedup,
/// the relay's replay of the already-applied blob at subscription open would
/// decrypt again (a NIP-07/46/55 prompt on every login) and re-apply the
/// remote blob over local edits made since the load.
///
/// The async decrypt+apply runs in a root-scoped task, so the sync callback
/// wrapper keeps the dispatcher listener non-blocking.
fn apply_live_event<B: PrefsBlob>(event: &nostr::event::Event) {
    let slot = B::SLOT;
    let event_id = event.id;
    // Phantom-decrypt prevention: skip our own published events, before
    // anything is spawned.
    if slot.last_published.peek().as_ref() == Some(&event_id) {
        return;
    }
    // Event-id dedup: the relay replays the already-applied blob when the
    // subscription opens; re-applying it would merge a stale trade list /
    // settings over newer local state.
    if slot.event_id.peek().as_ref() == Some(&event_id) {
        return;
    }
    let content = event.content.clone();
    crate::platform::spawn::spawn_forever_catch_unwind("user_prefs_live_apply", async move {
        let Some(guard) = check_and_lock(
            event_id,
            BlobSource::LiveSubscription,
            slot.event_id,
            slot.last_published,
        )
        .await
        else {
            return;
        };
        // Re-check under the apply mutex: `check_and_lock` tests the dedup
        // signal *before* locking, so two deliveries of the same event (the
        // SDK emits both `Event` and `Message` notifications) can both pass
        // it and would otherwise both prompt the signer. `mark_applied`
        // records the id while still holding the mutex, so this read is
        // authoritative once the lock is ours.
        if slot.event_id.peek().as_ref() == Some(&event_id) {
            return;
        }
        match B::open(content).await {
            Ok(blob) => {
                blob.apply(BlobSource::LiveSubscription);
                mark_applied(guard, slot.event_id, slot.load_state);
            }
            Err(e) => {
                log::debug!("user_prefs live ({}): decrypt failed: {e}", slot.name);
            }
        }
    });
}

async fn stop_slot_subscription<B: PrefsBlob>() {
    // End the Write borrow before the await (edition-2021 if-let scrutinee
    // temporaries live to the end of the statement — a guard held across
    // `shutdown().await` panics if the restart path writes the slot here).
    let sub = B::SLOT.subscription.write().take();
    if let Some(sub) = sub {
        sub.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::user_prefs::save::PendingSave;

    #[test]
    fn watcher_skips_version_zero_even_when_loaded() {
        assert!(!version_watcher_allowed(0, true, &Nip78LoadState::Loaded, "t"));
    }

    #[test]
    fn watcher_requires_authenticated() {
        assert!(!version_watcher_allowed(3, false, &Nip78LoadState::Loaded, "t"));
    }

    #[test]
    fn watcher_requires_loaded_state() {
        for state in [
            Nip78LoadState::Pending,
            Nip78LoadState::Loading,
            Nip78LoadState::LoadedDefaults,
            Nip78LoadState::Failed("timeout".into()),
        ] {
            assert!(
                !version_watcher_allowed(3, true, &state, "t"),
                "{state:?} must not publish a pre-load snapshot"
            );
        }
        assert!(version_watcher_allowed(3, true, &Nip78LoadState::Loaded, "t"));
    }

    /// Both slots are fully specified, and agree with the public constants
    /// and signals they group: a slot pointing at the other blob's marker
    /// would silently apply one blob's dedup to the other.
    #[test]
    fn slots_point_at_their_own_d_tags_caches_and_signals() {
        use crate::stores::user_prefs::{
            LAST_PUBLISHED_EVENT_ID, LAST_PUBLISHED_MOSTRO_EVENT_ID, MOSTRO_PREFS_CACHE_PREFIX,
            MOSTRO_PREFS_D_TAG, MOSTRO_PREFS_EVENT_ID, MOSTRO_PREFS_LOAD_STATE, PREFS_CACHE_PREFIX,
            PREFS_D_TAG, USER_PREFS_EVENT_ID, USER_PREFS_STATE,
        };
        let main = UserPrefsBlob::SLOT;
        assert_eq!(main.d_tag, PREFS_D_TAG);
        assert_eq!(main.cache_prefix, PREFS_CACHE_PREFIX);
        assert_eq!(main.debounce, Duration::from_millis(2000));
        assert!(std::ptr::eq(main.event_id, &USER_PREFS_EVENT_ID));
        assert!(std::ptr::eq(main.last_published, &LAST_PUBLISHED_EVENT_ID));
        assert!(std::ptr::eq(main.load_state, &USER_PREFS_STATE));

        let mostro = MostroPrefsBlob::SLOT;
        assert_eq!(mostro.d_tag, MOSTRO_PREFS_D_TAG);
        assert_eq!(mostro.cache_prefix, MOSTRO_PREFS_CACHE_PREFIX);
        assert_eq!(mostro.debounce, Duration::from_millis(500));
        assert!(std::ptr::eq(mostro.event_id, &MOSTRO_PREFS_EVENT_ID));
        assert!(std::ptr::eq(mostro.last_published, &LAST_PUBLISHED_MOSTRO_EVENT_ID));
        assert!(std::ptr::eq(mostro.load_state, &MOSTRO_PREFS_LOAD_STATE));

        // Each blob has its own save queue, and asking twice yields the same
        // one (the queues are module-level statics).
        let main_queue = UserPrefsBlob::queue() as *const Mutex<PendingSave<UserPrefsBlob>>;
        let mostro_queue =
            MostroPrefsBlob::queue() as *const Mutex<PendingSave<MostroPrefsBlob>>;
        assert_ne!(
            main_queue as *const u8,
            mostro_queue as *const u8,
            "each blob has its own save queue"
        );
        assert!(std::ptr::eq(
            UserPrefsBlob::queue(),
            <UserPrefsBlob as PrefsBlob>::queue()
        ));
    }
}
