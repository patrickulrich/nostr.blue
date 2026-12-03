//! Sidecar save + persistent subscription for unified preference blobs.
//!
//! ## Phase 2: Write migration (sidecar)
//!
//! Each existing per-store save function continues to publish its legacy
//! d-tag event (backward compat for pre-upgrade clients). Additionally,
//! it calls [`enqueue_main_from_signals`] or [`enqueue_mostro_from_signals`]
//! which snapshots the current GlobalSignals into a unified blob and
//! enqueues it for debounced publish.
//!
//! The debounce processor ([`start_debounce_processors`]) runs a background
//! task that coalesces rapid edits and publishes the unified blob after a
//! 2 s (main) or 500 ms (Mostro) quiet period.
//!
//! ## Phase 3: Persistent subscription (live cross-device sync)
//!
//! [`start_user_prefs_subscription`] subscribes to `nostr.blue/prefs` on the
//! user's NIP-65 outbox relays. When a new event arrives (from another
//! device), it is decrypted and applied to the existing GlobalSignals via
//! `apply_blob_to_signals`. Self-published events are skipped via
//! `LAST_PUBLISHED_EVENT_ID` to prevent phantom-decrypt prompts on
//! NIP-07/46/55, and already-applied event ids are skipped so the relay's
//! replay at subscription open is a no-op. Wired into
//! `auth_store::run_post_login_init` / `logout` via [`start_subscriptions`]
//! / [`stop_subscriptions`].

use std::time::Duration;

use dioxus::prelude::*;

use crate::stores::relay::wait_for_user_relays;
use crate::stores::ui::sidebar_store::Nip78LoadState;
use crate::stores::user_prefs::blob::UserPrefsBlob;
use crate::stores::user_prefs::mostro_blob::MostroPrefsBlob;
use crate::stores::user_prefs::save;
use crate::stores::user_prefs::{
    LAST_PUBLISHED_EVENT_ID, LAST_PUBLISHED_MOSTRO_EVENT_ID, MAX_RECENT_TRADES, MOSTRO_PREFS_D_TAG,
    MOSTRO_PREFS_EVENT_ID, MOSTRO_PREFS_LOAD_STATE, PREFS_D_TAG, USER_PREFS_EVENT_ID,
    USER_PREFS_STATE,
};

// ─── Subscription state ─────────────────────────────────────────────────

static PREFS_SUB: GlobalSignal<
    Option<crate::stores::subscription_manager::SpawnedSubscription>,
> = Signal::global(|| None);
static MOSTRO_PREFS_SUB: GlobalSignal<
    Option<crate::stores::subscription_manager::SpawnedSubscription>,
> = Signal::global(|| None);

// ─── Snapshot (read GlobalSignals → build blob) ─────────────────────────

/// localStorage key of the AI provider state cache. Mirrors the private
/// `ai_provider_store::STORAGE_KEY` (and the logout cleanup list in
/// `auth_store`); every write path keeps it current — the settings panels
/// call `cache_provider_state` before queuing a save, and the relay load
/// caches the decrypted state before publishing it to the UI.
const AI_PROVIDER_STATE_CACHE_KEY: &str = "nostr_blue_ai_provider_state";

/// Snapshot current GlobalSignals into a [`UserPrefsBlob`].
pub fn snapshot_main_blob() -> UserPrefsBlob {
    let settings = crate::stores::settings_store::SETTINGS.read().clone();
    let sidebar =
        crate::stores::ui::sidebar_store::SidebarPreferencesData {
            items_order: crate::stores::sidebar_store::SIDEBAR_ITEMS.read().clone(),
            items_per_page: *crate::stores::sidebar_store::SIDEBAR_SLOT_COUNT.read(),
            version: crate::stores::user_prefs::SIDEBAR_SCHEMA_VERSION,
        };
    let reactions = crate::stores::reactions_store::PREFERRED_REACTIONS.read().clone();
    let notifications_checked_at =
        *crate::stores::ui::notifications::NOTIFICATIONS_CHECKED_AT.read() as u64;
    // Back up the Mostro mnemonic (if keys are ready) so the Mostro identity
    // survives a localStorage wipe and syncs across devices.
    let mostro_mnemonic = crate::stores::mostro::try_get().map(|k| k.mnemonic.0.clone());

    UserPrefsBlob {
        version: 1,
        settings,
        sidebar,
        reactions,
        ai_credentials: snapshot_ai_state(),
        notifications_checked_at,
        cashu_terms_accepted: snapshot_cashu_terms(),
        p2p_terms_accepted: snapshot_p2p_terms(),
        mostro_mnemonic,
    }
}

/// Snapshot current Mostro-related GlobalSignals into a [`MostroPrefsBlob`].
pub fn snapshot_mostro_blob() -> MostroPrefsBlob {
    let settings = crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.read().clone();
    let node_config = crate::stores::mostro::node_config::MOSTRO_NODE_CONFIG
        .read()
        .clone();
    // Clone the whole store and let `bound_trades` sort + cap: taking the
    // first [`MAX_RECENT_TRADES`] entries in storage order (as before) can
    // drop the newest trades when the store is not sorted.
    let recent_trades = crate::stores::mostro::trade_store::TRADES.read().clone();
    let creation_ledger = crate::stores::mostro::creation_ledger::CREATION_LEDGER
        .read()
        .clone();

    let mut blob = MostroPrefsBlob {
        version: 1,
        settings,
        node_config,
        recent_trades,
        archive_cursor: carry_forward_archive_cursor(),
        creation_ledger,
    };
    // Newest-first, capped at the UI-visible `MAX_RECENT_TRADES`. The
    // spillover is not archived yet (nothing publishes the archive d-tag).
    let _spillover = blob.bound_trades();
    debug_assert!(blob.recent_trades.len() <= MAX_RECENT_TRADES);
    blob
}

/// Pick the archival-spillover cursor to write into a fresh snapshot.
///
/// `archive_cursor` is wire-format-only today: nothing publishes
/// `nostr.blue/p2p/trades-archive`, so there is no signal to read. Rather
/// than resetting it to `None` on every save (which would clobber a cursor
/// another client set), carry forward the value from the last relay-loaded
/// blob — `load_mostro_prefs` caches it per pubkey.
fn carry_forward_archive_cursor() -> Option<String> {
    let pubkey = crate::stores::nostr_client::get_cached_pubkey().ok()?;
    let cache_key = format!("{}{pubkey}", crate::stores::user_prefs::MOSTRO_PREFS_CACHE_PREFIX);
    archive_cursor_from_cache(crate::platform::storage::get::<String>(&cache_key).ok())
}

/// Pure: extract `archive_cursor` from a cached blob JSON (if any).
pub(crate) fn archive_cursor_from_cache(cached_json: Option<String>) -> Option<String> {
    cached_json
        .and_then(|json| serde_json::from_str::<MostroPrefsBlob>(&json).ok())
        .and_then(|blob| blob.archive_cursor)
}

/// The actual AI provider state / credentials, from the local cache.
///
/// The snapshot used to write `AiProviderState::default()` here, so every
/// unified-blob save recorded "no custom providers, no keys" — a device
/// restoring from that blob would come up with the AI chat logged out.
fn snapshot_ai_state() -> crate::stores::ui::ai_provider_store::AiProviderState {
    ai_state_from_cache(
        crate::platform::storage::get::<crate::stores::ui::ai_provider_store::AiProviderState>(
            AI_PROVIDER_STATE_CACHE_KEY,
        )
        .ok(),
    )
}

/// Pure: the cached AI state, or defaults when nothing is cached yet
/// (fresh install, storage unavailable, or post-logout — `logout` deletes
/// the key, so a logged-out snapshot can never carry stale credentials).
pub(crate) fn ai_state_from_cache(
    cached: Option<crate::stores::ui::ai_provider_store::AiProviderState>,
) -> crate::stores::ui::ai_provider_store::AiProviderState {
    cached.unwrap_or_default()
}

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

fn snapshot_cashu_terms() -> Option<u32> {
    #[cfg(feature = "cashu")]
    {
        if *crate::stores::cashu::TERMS_ACCEPTED.read() == Some(true) {
            return Some(1);
        }
    }
    None
}

fn snapshot_p2p_terms() -> Option<u32> {
    crate::stores::mostro::nip78::P2P_TERMS_VERSION_ACCEPTED
        .read()
        .filter(|_| {
            *crate::stores::mostro::nip78::P2P_TERMS_ACCEPTED.read() == Some(true)
        })
}

// ─── Sidecar enqueue (call from per-store save sites) ───────────────────

/// Enqueue a main blob save from current GlobalSignals.
/// Call this after any preference change that updates SETTINGS,
/// SIDEBAR_ITEMS, PREFERRED_REACTIONS, etc.
pub async fn enqueue_main_from_signals() {
    let blob = snapshot_main_blob();
    let should_start = save::enqueue_main(blob).await;
    if should_start {
        // Use spawn_forever_catch_unwind so the debounce timer survives
        // route changes (the caller's scope may be a route component that
        // unmounts before the 2s debounce fires).
        crate::platform::spawn::spawn_forever_catch_unwind(
            "user_prefs_main_debounce",
            debounce_and_publish_main(),
        );
    }
}

/// Enqueue a Mostro blob save from current GlobalSignals.
pub async fn enqueue_mostro_from_signals() {
    let blob = snapshot_mostro_blob();
    let should_start = save::enqueue_mostro(blob).await;
    if should_start {
        crate::platform::spawn::spawn_forever_catch_unwind(
            "user_prefs_mostro_debounce",
            debounce_and_publish_mostro(),
        );
    }
}

/// Debounce + publish drain loop for the main blob.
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
/// `take_main` had already removed the snapshot, silently dropping the save.
/// While waiting, newer enqueues overwrite `latest` (latest-wins coalescing
/// is preserved). `flush_all` at logout remains the explicit bypass.
async fn debounce_and_publish_main() {
    loop {
        crate::platform::timer::sleep(save::MAIN_DEBOUNCE).await;
        if !wait_for_signer_before_publish("main").await {
            return; // Logged out: flush_all (or nothing) owns the queue now.
        }
        if let Some((blob, _in_flight)) = save::take_main().await {
            if let Err(e) = save::publish_main(&blob).await {
                log::warn!("user_prefs sidecar: main publish failed: {e}");
            }
        } else {
            return; // Queue empty — reset in_flight and let the next enqueue spawn.
        }
    }
}

/// Debounce + publish drain loop for the Mostro blob. See
/// [`debounce_and_publish_main`] for the drain/hold semantics.
async fn debounce_and_publish_mostro() {
    loop {
        crate::platform::timer::sleep(save::MOSTRO_DEBOUNCE).await;
        if !wait_for_signer_before_publish("mostro").await {
            return;
        }
        if let Some((blob, _in_flight)) = save::take_mostro().await {
            if let Err(e) = save::publish_mostro(&blob).await {
                log::warn!("user_prefs sidecar: mostro publish failed: {e}");
            }
        } else {
            return;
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
/// NIP-65 outbox relays. Events from other devices are decrypted and applied
/// via `apply_blob_to_signals`.
///
/// Called from `run_post_login_init` once the initial load has completed.
/// A restart (re-login over a live session) must call [`stop_subscriptions`]
/// first: the guards here keep an existing subscription, and that one is
/// bound to the previous session's client.
pub async fn start_subscriptions() {
    start_user_prefs_subscription().await;
    start_mostro_prefs_subscription().await;
}

/// Stop both persistent subscriptions. Call from `logout()` and before a
/// re-login's [`start_subscriptions`]. Idempotent.
pub async fn stop_subscriptions() {
    stop_user_prefs_subscription().await;
    stop_mostro_prefs_subscription().await;
}

async fn start_user_prefs_subscription() {
    if !crate::stores::auth_store::is_authenticated() {
        return;
    }
    if PREFS_SUB.read().is_some() {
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
        Duration::from_secs(5),
        "user_prefs::start_user_prefs_subscription",
    )
    .await;
    let filter = nostr::filter::Filter::new()
        .author(pubkey)
        .kind(nostr::event::Kind::from(30078))
        .identifier(PREFS_D_TAG)
        .limit(1);
    match crate::stores::subscription_manager::spawn_subscription_forever(
        client,
        crate::stores::subscription_manager::SubTarget::Auto(filter),
        None, // stay open indefinitely
        // App-lifetime listener: no stale check (stop_subscriptions owns
        // the lifecycle).
        #[allow(clippy::arc_with_non_send_sync)]
        std::sync::Arc::new(std::sync::Mutex::new(Box::new(|| false))),
        #[allow(clippy::arc_with_non_send_sync)]
        std::sync::Arc::new(std::sync::Mutex::new(Box::new(
            |event: &nostr::event::Event| {
                // Phantom-decrypt prevention: skip our own published events.
                if LAST_PUBLISHED_EVENT_ID.peek().as_ref() == Some(&event.id) {
                    return;
                }
                apply_prefs_live_event(event);
            },
        ))),
    )
    .await
    {
        Ok(sub) => {
            *PREFS_SUB.write() = Some(sub);
            log::info!("user_prefs: live subscription started");
        }
        Err(e) => {
            log::warn!("user_prefs: failed to start subscription: {e}");
        }
    }
}

/// Decrypt + apply a live `nostr.blue/prefs` blob event.
///
/// Goes through `apply::check_and_lock` — event-id dedup, phantom-self skip
/// and the apply mutex — exactly like the bootstrap load. Without the dedup,
/// the relay's replay of the already-applied blob at subscription open would
/// decrypt again (a NIP-07/46/55 prompt on every login) and re-apply the
/// remote blob over local edits made since the load.
fn apply_prefs_live_event(event: &nostr::event::Event) {
    let content = event.content.clone();
    let event_id = event.id;
    // Spawn the async decrypt+apply; the sync callback wrapper keeps
    // the dispatcher listener non-blocking.
    dioxus::prelude::spawn(async move {
        let Some(guard) = crate::stores::user_prefs::apply::check_and_lock(
            event_id,
            crate::stores::user_prefs::apply::BlobSource::LiveSubscription,
            &USER_PREFS_EVENT_ID,
            &LAST_PUBLISHED_EVENT_ID,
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
        if USER_PREFS_EVENT_ID.peek().as_ref() == Some(&event_id) {
            return;
        }
        match crate::stores::user_prefs::encrypt::decrypt_from_self_signer(&content, event_id)
            .await
        {
            Ok(blob) => {
                crate::stores::user_prefs::load::apply_blob_to_signals(
                    &blob,
                    crate::stores::user_prefs::apply::BlobSource::LiveSubscription,
                );
                crate::stores::user_prefs::apply::mark_applied(
                    guard,
                    &USER_PREFS_EVENT_ID,
                    &USER_PREFS_STATE,
                );
            }
            Err(e) => {
                log::debug!("user_prefs live: decrypt failed: {e}");
            }
        }
    });
}

async fn start_mostro_prefs_subscription() {
    if !crate::stores::auth_store::is_authenticated() {
        return;
    }
    if MOSTRO_PREFS_SUB.read().is_some() {
        return;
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
        Duration::from_secs(5),
        "user_prefs::start_mostro_prefs_subscription",
    )
    .await;
    let filter = nostr::filter::Filter::new()
        .author(pubkey)
        .kind(nostr::event::Kind::from(30078))
        .identifier(MOSTRO_PREFS_D_TAG)
        .limit(1);
    match crate::stores::subscription_manager::spawn_subscription_forever(
        client,
        crate::stores::subscription_manager::SubTarget::Auto(filter),
        None, // stay open indefinitely
        #[allow(clippy::arc_with_non_send_sync)]
        std::sync::Arc::new(std::sync::Mutex::new(Box::new(|| false))),
        #[allow(clippy::arc_with_non_send_sync)]
        std::sync::Arc::new(std::sync::Mutex::new(Box::new(
            |event: &nostr::event::Event| {
                // Phantom-decrypt prevention.
                if LAST_PUBLISHED_MOSTRO_EVENT_ID.peek().as_ref() == Some(&event.id) {
                    return;
                }
                // Event-id dedup: the relay replays the already-applied blob
                // when the subscription opens; re-applying it would merge a
                // stale trade list / ledger over newer local state.
                if MOSTRO_PREFS_EVENT_ID.peek().as_ref() == Some(&event.id) {
                    return;
                }
                match crate::stores::user_prefs::encrypt::decrypt_from_self_mostro::<MostroPrefsBlob>(
                    &event.content,
                ) {
                    Ok(blob) => {
                        crate::stores::user_prefs::load::apply_mostro_blob_to_signals(&blob);
                        *MOSTRO_PREFS_EVENT_ID.write() = Some(event.id);
                        *MOSTRO_PREFS_LOAD_STATE.write() =
                            crate::stores::ui::sidebar_store::Nip78LoadState::Loaded;
                    }
                    Err(e) => {
                        log::debug!("user_prefs mostro live: decrypt failed: {e}");
                    }
                }
            },
        ))),
    )
    .await
    {
        Ok(sub) => {
            *MOSTRO_PREFS_SUB.write() = Some(sub);
            log::info!("user_prefs: Mostro live subscription started");
        }
        Err(e) => {
            log::warn!("user_prefs: failed to start Mostro subscription: {e}");
        }
    }
}

/// Listen for live `nostr.blue/prefs` events and apply them.
async fn stop_user_prefs_subscription() {
    // End the Write borrow before the await (edition-2021 if-let scrutinee
    // temporaries live to the end of the statement — a guard held across
    // `shutdown().await` panics if the restart path writes PREFS_SUB here).
    let sub = PREFS_SUB.write().take();
    if let Some(sub) = sub {
        sub.shutdown().await;
    }
}

async fn stop_mostro_prefs_subscription() {
    let sub = MOSTRO_PREFS_SUB.write().take();
    if let Some(sub) = sub {
        sub.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ─── Version-watcher gate ───────────────────────────────────────────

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

    // ─── Snapshot placeholders ──────────────────────────────────────────

    #[test]
    fn ai_state_comes_from_the_cache_not_defaults() {
        use crate::stores::ui::ai_provider_store::{AiProviderState, CustomAiProvider};
        let cached = AiProviderState {
            selected_provider_id: "custom-a".to_string(),
            custom_providers: vec![CustomAiProvider {
                id: "custom-a".to_string(),
                name: "Custom A".to_string(),
                base_url: "https://example.com/v1".to_string(),
                api_key: "secret-a".to_string(),
                provider_kind: crate::stores::ui::ai_provider_store::AiProviderKind::OpenAiCompatible,
                default_model: None,
            }],
            ..Default::default()
        };
        assert_eq!(ai_state_from_cache(Some(cached.clone())), cached);
        // No cache (fresh install / post-logout) → defaults, never stale.
        assert_eq!(ai_state_from_cache(None), AiProviderState::default());
    }

    #[test]
    fn archive_cursor_is_carried_forward_from_the_cached_blob() {
        let blob = MostroPrefsBlob {
            archive_cursor: Some("1700000000:abc".to_string()),
            ..Default::default()
        };
        let json = serde_json::to_string(&blob).expect("serialize");
        assert_eq!(
            archive_cursor_from_cache(Some(json)),
            Some("1700000000:abc".to_string())
        );
        assert_eq!(archive_cursor_from_cache(Some("not json".to_string())), None);
        assert_eq!(archive_cursor_from_cache(None), None);
    }
}
