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
#[cfg(feature = "mostro")]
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
#[cfg_attr(not(any(feature = "mostro", test)), allow(dead_code))]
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

/// Wait briefly for a slot's initial NIP-78 load to leave `Pending`/`Loading`
/// so edits made right after login merge onto the remote blob instead of
/// clobbering it. Returns `true` when settled to `Loaded` or `LoadedDefaults`.
async fn wait_for_slot_settled<B: PrefsBlob>(session_gen: u64, max_wait: Duration) -> bool {
    let deadline = crate::platform::timestamp::now_millis()
        .saturating_add(max_wait.as_millis().min(u64::MAX as u128) as u64);
    loop {
        if !crate::stores::auth_store::session_current(session_gen) {
            return false;
        }
        let state = B::SLOT.load_state.peek().clone();
        match state {
            Nip78LoadState::Loaded | Nip78LoadState::LoadedDefaults => return true,
            Nip78LoadState::Failed(_) => return false,
            Nip78LoadState::Pending | Nip78LoadState::Loading => {
                if crate::platform::timestamp::now_millis() >= deadline {
                    return false;
                }
                crate::platform::timer::sleep_ms(150).await;
            }
        }
    }
}

/// Enqueue a save of one blob, snapshotted fail-closed from the current GlobalSignals.
/// Call this after any change to a preference that the blob persists.
pub async fn enqueue_from_signals<B: PrefsBlob>() {
    let blob = match B::try_snapshot() {
        Ok(b) => b,
        Err(e) => {
            log::warn!("user_prefs sidecar: {} snapshot aborted: {e}", B::SLOT.name);
            return;
        }
    };
    if let Some(guard) = save::enqueue::<B>(blob) {
        // `spawn_forever_catch_unwind`, never a scope-bound spawn: the
        // debounce timer has to survive route changes (the caller's scope
        // may be a route component that unmounts before the debounce
        // fires). Passing `guard` ensures every early exit, panic, or task
        // cancellation releases `in_flight` automatically.
        crate::platform::spawn::spawn_forever_catch_unwind(
            B::SLOT.debounce_task,
            debounce_and_publish::<B>(guard),
        );
    }
}

/// Enqueue a main blob save (`nostr.blue/prefs`) from current GlobalSignals.
pub async fn enqueue_main_from_signals() {
    enqueue_from_signals::<UserPrefsBlob>().await
}

/// Enqueue a Mostro blob save (`nostr.blue/p2p`) from current GlobalSignals.
#[cfg(feature = "mostro")]
pub async fn enqueue_mostro_from_signals() {
    enqueue_from_signals::<MostroPrefsBlob>().await
}

/// Publish the main blob (`nostr.blue/prefs`) now, snapshotted fail-closed from
/// the current GlobalSignals — waiting briefly if initial NIP-78 load is still
/// settling. See [`save::publish_now`] for failure behavior.
pub async fn publish_main_now() -> Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    if !wait_for_slot_settled::<UserPrefsBlob>(session_gen, Duration::from_secs(10)).await {
        return Err(format!(
            "Refusing to publish main prefs before initial NIP-78 load settles (state: {:?})",
            super::USER_PREFS_STATE.peek()
        ));
    }
    let blob = UserPrefsBlob::try_snapshot()?;
    save::publish_now(blob).await
}

/// [`publish_main_now`] for the Mostro blob (`nostr.blue/p2p`).
#[cfg(feature = "mostro")]
pub async fn publish_mostro_now() -> Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    if !wait_for_slot_settled::<MostroPrefsBlob>(session_gen, Duration::from_secs(10)).await {
        return Err(format!(
            "Refusing to publish mostro prefs before initial NIP-78 load settles (state: {:?})",
            super::MOSTRO_PREFS_LOAD_STATE.peek()
        ));
    }
    let blob = MostroPrefsBlob::try_snapshot()?;
    save::publish_now(blob).await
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
async fn debounce_and_publish<B: PrefsBlob>(mut guard: save::InFlightGuard<B>) {
    let name = B::SLOT.name;
    let session_gen = crate::stores::auth_store::session_generation();
    const MAX_CONSECUTIVE_FAILURES: u32 = 3;
    let mut consecutive_failures: u32 = 0;

    loop {
        crate::platform::timer::sleep(B::SLOT.debounce).await;
        if !crate::stores::auth_store::session_current(session_gen) {
            return;
        }
        if !wait_for_signer_before_publish(name, session_gen).await {
            return; // Logged out or switched account: `guard` drops & releases in_flight.
        }
        if !wait_for_slot_settled::<B>(session_gen, Duration::from_secs(30)).await {
            log::warn!(
                "user_prefs sidecar: deferring {name} publish because initial NIP-78 load has not settled (state: {:?})",
                B::SLOT.load_state.peek()
            );
            // `guard` drops cleanly releasing `in_flight` without discarding the
            // pending snapshot, so a later edit or flush once loaded will persist it.
            return;
        }
        if !crate::stores::auth_store::session_current(session_gen) {
            return;
        }
        // Acquire per-queue drain lock ONLY after debounce sleep and signer wait
        // so logout flush never stalls waiting behind a sleeping debounce task.
        let _drain = B::queue().lock_drain().await;
        if !crate::stores::auth_store::session_current(session_gen) {
            return;
        }
        match save::take_or_release::<B>(guard) {
            Ok((_queued_blob, active_guard)) => {
                guard = active_guard;
                // Re-snapshot fail-closed after settling so any remote NIP-78 data
                // loaded during the debounce window is preserved rather than clobbered.
                let fresh_blob = match B::try_snapshot() {
                    Ok(b) => b,
                    Err(e) => {
                        log::warn!("user_prefs sidecar: {name} fail-closed snapshot aborted: {e}");
                        return;
                    }
                };
                match save::publish(&fresh_blob).await {
                    Ok(()) => {
                        consecutive_failures = 0;
                    }
                    Err(e) => {
                        log::warn!("user_prefs sidecar: {name} publish failed: {e}");
                        if crate::stores::auth_store::session_current(session_gen) {
                            // Re-insert only if no newer edit arrived mid-publish.
                            save::requeue_if_empty_slot(fresh_blob);
                        } else {
                            return;
                        }
                        consecutive_failures = consecutive_failures.saturating_add(1);
                        if consecutive_failures >= MAX_CONSECUTIVE_FAILURES {
                            log::warn!(
                                "user_prefs sidecar: {name} pausing retries after {consecutive_failures} failures (snapshot kept for next edit/flush)"
                            );
                            return;
                        }
                        drop(_drain);
                        crate::platform::timer::sleep(Duration::from_secs(
                            u64::from(consecutive_failures) * 2,
                        ))
                        .await;
                    }
                }
            }
            Err(()) => {
                return; // Queue empty — `in_flight` atomically released under lock.
            }
        }
    }
}

/// Hold until the main signer attaches, in bounded 10s windows (mostro
/// restore-loop convention: re-poll rather than hard give-up). Returns false
/// once the session ends or changes so the caller exits without publishing
/// stale account data.
async fn wait_for_signer_before_publish(which: &str, session_gen: u64) -> bool {
    loop {
        if !crate::stores::auth_store::session_current(session_gen) {
            return false;
        }
        if crate::stores::nostr_client::wait_for_signer(
            Duration::from_secs(10),
            &format!("user_prefs sidecar ({which}) publish"),
        )
        .await
        {
            return crate::stores::auth_store::session_current(session_gen);
        }
        if !crate::stores::auth_store::is_authenticated()
            || !crate::stores::auth_store::session_current(session_gen)
        {
            log::debug!("user_prefs sidecar: {which} publish aborted — session ended");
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
    #[cfg(feature = "mostro")]
    start_slot_subscription::<MostroPrefsBlob>().await;
}

/// Stop both persistent subscriptions. Call from `logout()` and before a
/// re-login's [`start_subscriptions`]. Idempotent.
pub async fn stop_subscriptions() {
    stop_slot_subscription::<UserPrefsBlob>().await;
    #[cfg(feature = "mostro")]
    stop_slot_subscription::<MostroPrefsBlob>().await;
}

async fn start_slot_subscription<B: PrefsBlob>() {
    if !crate::stores::auth_store::is_authenticated() {
        return;
    }
    let session_gen = crate::stores::auth_store::session_generation();
    let slot = B::SLOT;
    if slot.subscription.read().is_some() {
        return; // already running
    }
    let pubkey = match crate::stores::nostr_client::get_cached_pubkey() {
        Ok(pk) => pk,
        Err(_) => return,
    };
    wait_for_user_relays(
        RELAY_GATE,
        &format!("user_prefs::start_{}_subscription", slot.name),
    )
    .await;
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }
    let client = match crate::stores::nostr_client::get_client() {
        Some(c) => c,
        None => return,
    };
    let filter = nostr::filter::Filter::new()
        .author(pubkey)
        .kind(nostr::event::Kind::from(30078))
        .identifier(slot.d_tag)
        .limit(1);
    match crate::stores::subscription_manager::spawn_subscription_forever(
        client,
        crate::stores::subscription_manager::SubTarget::Auto(filter),
        None, // stay open indefinitely
        #[allow(clippy::arc_with_non_send_sync)]
        Arc::new(Mutex::new(Box::new(move || {
            !crate::stores::auth_store::session_current(session_gen)
        }))),
        #[allow(clippy::arc_with_non_send_sync)]
        Arc::new(Mutex::new(Box::new(
            move |event: &nostr::event::Event| apply_live_event::<B>(event, session_gen, pubkey),
        ))),
    )
    .await
    {
        Ok(sub) => {
            if !crate::stores::auth_store::session_current(session_gen) {
                sub.shutdown().await;
                return;
            }
            *slot.subscription.write() = Some(sub);
            log::info!("user_prefs: live subscription started ({})", slot.name);
        }
        Err(e) => {
            log::warn!("user_prefs: failed to start {} subscription: {e}", slot.name);
        }
    }
}

fn apply_live_event<B: PrefsBlob>(
    event: &nostr::event::Event,
    session_gen: u64,
    expected_pubkey: nostr::key::PublicKey,
) {
    if !crate::stores::auth_store::session_current(session_gen) {
        return;
    }
    if event.pubkey != expected_pubkey {
        log::warn!(
            "user_prefs live ({}): ignoring event {} authored by unexpected pubkey {}",
            B::SLOT.name,
            event.id,
            event.pubkey
        );
        return;
    }
    let slot = B::SLOT;
    let event_id = event.id;
    let event_ts = event.created_at.as_secs();
    // Monotonicity: never roll back newer local/relay prefs with an older replay.
    if slot
        .event_created_at
        .peek()
        .is_some_and(|prev_ts| event_ts < prev_ts)
    {
        return;
    }
    // Phantom-decrypt prevention: skip our own recently published events
    // (16-entry ring buffer handles rapid back-to-back & same-second echoes)
    // before anything is spawned.
    if slot.was_recently_published(&event_id) {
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
        if !crate::stores::auth_store::session_current(session_gen) {
            return;
        }
        let Some(guard) = check_and_lock(
            event_id,
            event_ts,
            BlobSource::LiveSubscription,
            &slot,
        )
        .await
        else {
            return;
        };
        if !crate::stores::auth_store::session_current(session_gen) {
            return;
        }
        match B::open(content).await {
            Ok(blob) => {
                if !crate::stores::auth_store::session_current(session_gen) {
                    return;
                }
                blob.apply(BlobSource::LiveSubscription);
                let cache_key = format!("{}{expected_pubkey}", slot.cache_prefix);
                let cacheable = blob.sanitized_for_local_cache();
                if let Ok(json) = serde_json::to_string(&cacheable) {
                    let _ = crate::platform::storage::set(&cache_key, &json);
                }
                mark_applied(guard, &slot);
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
    #[cfg(feature = "mostro")]
    use crate::stores::user_prefs::save::SaveQueue;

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
            LAST_PUBLISHED_EVENT_ID, PREFS_CACHE_PREFIX, PREFS_D_TAG, USER_PREFS_EVENT_ID,
            USER_PREFS_STATE,
        };
        let main = UserPrefsBlob::SLOT;
        assert_eq!(main.d_tag, PREFS_D_TAG);
        assert_eq!(main.cache_prefix, PREFS_CACHE_PREFIX);
        assert_eq!(main.debounce, Duration::from_millis(2000));
        assert!(std::ptr::eq(main.event_id, &USER_PREFS_EVENT_ID));
        assert!(std::ptr::eq(main.last_published, &LAST_PUBLISHED_EVENT_ID));
        assert!(std::ptr::eq(main.load_state, &USER_PREFS_STATE));

        #[cfg(feature = "mostro")]
        {
            use crate::stores::user_prefs::{
                LAST_PUBLISHED_MOSTRO_EVENT_ID, MOSTRO_PREFS_CACHE_PREFIX, MOSTRO_PREFS_D_TAG,
                MOSTRO_PREFS_EVENT_ID, MOSTRO_PREFS_LOAD_STATE,
            };
            let mostro = MostroPrefsBlob::SLOT;
            assert_eq!(mostro.d_tag, MOSTRO_PREFS_D_TAG);
            assert_eq!(mostro.cache_prefix, MOSTRO_PREFS_CACHE_PREFIX);
            assert_eq!(mostro.debounce, Duration::from_millis(500));
            assert!(std::ptr::eq(mostro.event_id, &MOSTRO_PREFS_EVENT_ID));
            assert!(std::ptr::eq(
                mostro.last_published,
                &LAST_PUBLISHED_MOSTRO_EVENT_ID
            ));
            assert!(std::ptr::eq(mostro.load_state, &MOSTRO_PREFS_LOAD_STATE));

            // Each blob has its own save queue, and asking twice yields the same
            // one (the queues are module-level statics).
            let main_queue = UserPrefsBlob::queue() as *const SaveQueue<UserPrefsBlob>;
            let mostro_queue =
                MostroPrefsBlob::queue() as *const SaveQueue<MostroPrefsBlob>;
            assert_ne!(
                main_queue as *const u8,
                mostro_queue as *const u8,
                "each blob has its own save queue"
            );
        }
        assert!(std::ptr::eq(
            UserPrefsBlob::queue(),
            <UserPrefsBlob as PrefsBlob>::queue()
        ));
    }
}
