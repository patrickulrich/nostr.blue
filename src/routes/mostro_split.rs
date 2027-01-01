//! Mostro P2P Exchange vertical route wrappers, lazy background shell runtime,
//! and coarse `wasm-split` boundary (`module = "mostro"`).
//!
//! All `/mostro/*` routes, `/settings/mostro`, `P2POrderViewer`, background
//! trade monitoring, session restore, and `MostroPrefsBlob` NIP-78 sync live
//! behind a single `MOSTRO_LOADER` split chunk so `nostrblue-mostro-ui`,
//! `nostrblue-mostro`, and `mostro-core` stay out of first-visit `main.wasm`
//! unless the user has local Mostro state or navigates to a Mostro surface.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Once};

use dioxus::prelude::*;
use nostrblue_core::lifecycle;

use crate::components::lazy_vertical::LazyVerticalBoundary;

static MOSTRO_HOOKS_INIT: Once = Once::new();
const NO_SESSION_GEN: u64 = u64::MAX;
static MOSTRO_PREFS_LOAD_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static MOSTRO_PREFS_SUB_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static MOSTRO_PREFS_LOAD_SEQ: AtomicU64 = AtomicU64::new(0);
static LAST_POST_LISTS_GEN: AtomicU64 = AtomicU64::new(NO_SESSION_GEN);

fn try_claim_post_lists_generation(generation: u64) -> bool {
    let mut current = LAST_POST_LISTS_GEN.load(Ordering::Acquire);
    loop {
        if current != NO_SESSION_GEN && current >= generation {
            return false;
        }
        match LAST_POST_LISTS_GEN.compare_exchange_weak(
            current,
            generation,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return true,
            Err(observed) => current = observed,
        }
    }
}

/// Lightweight check (zero `nostrblue-mostro-ui` static edges) for whether this
/// device/account has local Mostro keys, daemon config, trades, or a `/mostro`
/// deep-link active. If true, activates `MOSTRO_ACTIVATED` so `Layout` mounts
/// the deferred Mostro runtime chunk after first paint.
pub fn maybe_activate_mostro_from_local_state() {
    if has_local_mostro_state() {
        lifecycle::activate_mostro();
    }
}

pub fn has_local_mostro_state() -> bool {
    if crate::platform::storage::get::<serde_json::Value>("mostro_node_config").is_ok()
        || crate::platform::storage::get::<serde_json::Value>("mostro_trades_v1").is_ok()
        || crate::platform::secure_storage::get_secret("mostro_mnemonic").is_some()
        || crate::platform::storage::get::<String>("mostro_mnemonic").is_ok()
    {
        return true;
    }
    if let Some(pk) = crate::stores::auth_store::get_pubkey() {
        let pk_lower = pk.trim().to_ascii_lowercase();
        if !pk_lower.is_empty() {
            let scoped_mnemonic = format!("mostro_mnemonic_{pk_lower}");
            let scoped_trades = format!("mostro_trades_v2_{pk_lower}");
            let scoped_node = format!("mostro_node_config_{pk_lower}");
            if crate::platform::secure_storage::get_secret(&scoped_mnemonic).is_some()
                || crate::platform::storage::get::<String>(&scoped_mnemonic).is_ok()
                || crate::platform::storage::get::<serde_json::Value>(&scoped_trades).is_ok()
                || crate::platform::storage::get::<serde_json::Value>(&scoped_node).is_ok()
            {
                return true;
            }
        }
    }
    // Cold-start native deep link queued before chunk mount (`H6`).
    if crate::platform::storage::get::<Option<String>>("mostro_pending_deeplink")
        .ok()
        .flatten()
        .is_some_and(|s| !s.trim().is_empty())
    {
        return true;
    }
    #[cfg(target_arch = "wasm32")]
    if let Some(win) = web_sys::window() {
        if let Ok(path) = win.location().pathname()
            && (path.starts_with("/mostro")
                || path.starts_with("/p2p")
                || path.starts_with("/settings/mostro"))
        {
            return true;
        }
        if let Ok(search) = win.location().search()
            && search.contains("mostro")
        {
            return true;
        }
        // Cold-start `#mostro:...` hash deep links (`H6`).
        if let Ok(hash) = win.location().hash()
            && hash.to_ascii_lowercase().contains("mostro:")
        {
            return true;
        }
    }
    false
}

/// Lightweight check (zero `nostrblue-mostro-ui` static edges) for whether the
/// active account has active Mostro trades or unclaimed slashed-bond payouts in
/// local storage when the Mostro split chunk has not been mounted yet.
pub fn has_mostro_blockers_lightweight() -> bool {
    let pk = crate::stores::auth_store::get_pubkey();
    let scoped_summary = lifecycle::mostro_storage_keys::has_blockers_key(pk.as_deref());
    if let Ok(blocked) = crate::platform::storage::get::<bool>(&scoped_summary) {
        return blocked;
    }
    if scoped_summary != lifecycle::mostro_storage_keys::LEGACY_HAS_BLOCKERS
        && let Ok(blocked) = crate::platform::storage::get::<bool>(
            lifecycle::mostro_storage_keys::LEGACY_HAS_BLOCKERS,
        )
    {
        return blocked;
    }

    // Legacy plaintext fallback for pre-v2 trade caches.
    let mut keys = Vec::new();
    if let Some(pk) = pk {
        let pk_lower = pk.trim().to_ascii_lowercase();
        if !pk_lower.is_empty() {
            keys.push(format!("mostro_trades_v2_{pk_lower}"));
        }
    }
    keys.push("mostro_trades_v1".to_string());
    for key in keys {
        let Ok(trades) = crate::platform::storage::get::<Vec<serde_json::Value>>(&key) else {
            continue;
        };
        for trade in trades {
            let status = trade
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let is_terminal = matches!(
                status,
                "success"
                    | "canceled"
                    | "cooperatively-canceled"
                    | "canceled-by-admin"
                    | "expired"
            );
            if !is_terminal {
                return true;
            }
            let needs_payout = trade
                .get("needs_bond_payout")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let completed = trade
                .get("bond_payout_completed")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if needs_payout && !completed {
                return true;
            }
        }
    }
    false
}

/// Lightweight check (zero `nostrblue-mostro-ui` static edges) for whether a
/// dedicated Mostro mnemonic exists in local or secure storage for the active
/// account (or legacy unscoped slot).
pub fn has_dedicated_mostro_mnemonic_lightweight() -> bool {
    let scoped = crate::stores::auth_store::get_pubkey()
        .map(|pk| pk.trim().to_ascii_lowercase())
        .filter(|pk| !pk.is_empty())
        .map(|pk| format!("mostro_mnemonic_{pk}"))
        .unwrap_or_else(|| "mostro_mnemonic".to_string());
    if crate::platform::secure_storage::get_secret(&scoped)
        .or_else(|| crate::platform::storage::get::<String>(&scoped).ok())
        .is_some_and(|m| !m.trim().is_empty())
    {
        return true;
    }
    if scoped != "mostro_mnemonic"
        && crate::platform::secure_storage::get_secret("mostro_mnemonic")
            .or_else(|| crate::platform::storage::get::<String>("mostro_mnemonic").ok())
            .is_some_and(|m| !m.trim().is_empty())
    {
        return true;
    }
    false
}

/// Lightweight logout storage sweep when the Mostro split chunk was never
/// mounted in this session (avoids statically linking `nostrblue-mostro-ui`).
/// Delegates to the shared `mostro_storage_keys` registry so lightweight and
/// full sweeps can never drift (`H1`).
pub fn reset_mostro_storage_lightweight(account_pubkey: Option<&str>) {
    lifecycle::mostro_storage_keys::sweep_mostro_storage_for_account(account_pubkey);
}

/// Purge per-account Mostro storage keys directly without statically linking
/// `nostrblue-mostro-ui` into `main.wasm` (`H15`).
pub fn purge_account_storage_lightweight(pubkey_hex: &str) {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    if pk.is_empty() {
        return;
    }
    lifecycle::mostro_storage_keys::sweep_mostro_storage_for_account(Some(&pk));
    let mnemonic_key = format!("mostro_mnemonic_{pk}");
    let trade_idx_key = format!("mostro_trade_index_{pk}");
    let privacy_key = format!("mostro_privacy_mode_{pk}");
    let epoch_key = lifecycle::mostro_storage_keys::identity_epoch_key(Some(&pk));
    let epoch_seq_key = format!("mostro_identity_epoch_seq_{pk}");
    let floor_idx = lifecycle::mostro_storage_keys::index_floor_index_key(Some(&pk));
    if let Ok(json) = crate::platform::storage::get::<String>(&floor_idx)
        && let Ok(keys) = serde_json::from_str::<Vec<String>>(&json)
    {
        for k in keys {
            let _ = crate::platform::storage::delete(&k);
        }
    }
    let _ = crate::platform::storage::delete(&floor_idx);
    let _ = crate::platform::secure_storage::delete_secret(&mnemonic_key);
    let _ = crate::platform::storage::delete(&mnemonic_key);
    let _ = crate::platform::storage::delete(&trade_idx_key);
    let _ = crate::platform::storage::delete(&privacy_key);
    let _ = crate::platform::storage::delete(&epoch_key);
    let _ = crate::platform::storage::delete(&epoch_seq_key);
}

struct MostroRuntimeImpl;

impl lifecycle::MostroRuntimePort for MostroRuntimeImpl {
    fn unregister_monitors(&self) -> lifecycle::LocalBoxFuture<'static, ()> {
        Box::pin(async {
            nostrblue_mostro_ui::stores::mostro::client::unregister_monitors().await;
        })
    }

    fn on_vault_unlock(&self) {
        init_mostro_for_active_session();
    }

    fn on_login_post_lists(&self, generation: u64) -> lifecycle::LocalBoxFuture<'static, ()> {
        Box::pin(async move {
            if !crate::stores::auth_store::session_current(generation) {
                return;
            }
            if !try_claim_post_lists_generation(generation) {
                return;
            }
            // Re-hydrate per-session keys & caches on every account login/switch (`C5`),
            // not only on the first tab mount.
            init_mostro_for_active_session();
            nostrblue_mostro_ui::stores::mostro::client::start_background_trade_monitor().await;
            if !crate::stores::auth_store::session_current(generation) {
                return;
            }
            crate::platform::spawn::spawn_forever_catch_unwind(
                "mostro_cleanup_loops",
                async move {
                    nostrblue_mostro_ui::stores::mostro::cleanup::run_all_cleanup_loops().await;
                },
            );
            nostrblue_mostro_ui::stores::mostro::notification_store::init_from_cache();
            nostrblue_mostro_ui::stores::mostro::chat_read_state::hydrate_unread_counts();
            // One-time legacy migration fallback: only fetch the retired standalone
            // `nostr.blue/p2p/notifications` NIP-78 event if `MostroPrefsBlob` has
            // not populated notifications yet (`H14`).
            let needs_legacy_notif_migration = nostrblue_mostro_ui::stores::mostro::notification_store::NOTIFICATIONS
                .peek()
                .is_empty()
                && !matches!(
                    *crate::stores::user_prefs::MOSTRO_SLOT.load_state.peek(),
                    crate::stores::ui::sidebar_store::Nip78LoadState::Loaded
                );
            if needs_legacy_notif_migration {
                crate::platform::spawn::spawn_forever_catch_unwind(
                    "mostro_notifications_refresh",
                    async move {
                        let _ = nostrblue_mostro_ui::stores::mostro::notification_store::refresh_from_relays().await;
                    },
                );
            }
        })
    }

    fn accept_p2p_terms(&self) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        Box::pin(async {
            nostrblue_mostro_ui::stores::mostro::nip78::accept_p2p_terms().await
        })
    }

    fn load_and_migrate_prefs(&self) -> lifecycle::LocalBoxFuture<'static, ()> {
        Box::pin(async {
            use crate::stores::ui::sidebar_store::Nip78LoadState;
            use crate::stores::user_prefs::load::{load_slot, SlotLoad};
            use crate::stores::user_prefs::migration::MostroLoadInFlightGuard;
            use crate::stores::user_prefs::mostro_blob::MostroPrefsBlob;
            use crate::stores::user_prefs::MOSTRO_SLOT;

            let session_gen = crate::stores::auth_store::session_generation();
            let seq_before = MOSTRO_PREFS_LOAD_SEQ.load(Ordering::Acquire);
            let _in_flight = MostroLoadInFlightGuard::enter();
            let _lock = MOSTRO_PREFS_LOAD_LOCK.lock().await;
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            // If another concurrent caller finished a load while we waited on
            // the lock, reuse its result rather than issuing a duplicate fetch.
            if MOSTRO_PREFS_LOAD_SEQ.load(Ordering::Acquire) != seq_before {
                return;
            }
            if matches!(
                *MOSTRO_SLOT.load_state.peek(),
                Nip78LoadState::Loaded | Nip78LoadState::LoadedDefaults
            ) {
                return;
            }

            // Ensure `MOSTRO_KEYS` and local caches are hydrated for the newly
            // signed-in account BEFORE `MostroPrefsBlob::open()` attempts to
            // decrypt the NIP-78 blob (`C5`).
            init_mostro_for_active_session();

            let mostro = load_slot::<MostroPrefsBlob>().await;
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            let mostro_confirmed_absent = matches!(mostro, SlotLoad::NotFound)
                && matches!(
                    *MOSTRO_SLOT.load_state.peek(),
                    Nip78LoadState::LoadedDefaults
                );
            if mostro_confirmed_absent
                && let Err(e) =
                    nostrblue_mostro_ui::stores::p2p_settings::load_legacy_settings().await
            {
                log::warn!("Failed to load P2P settings: {e}");
            }
            if !crate::stores::auth_store::session_current(session_gen) {
                return;
            }
            if let Err(e) =
                nostrblue_mostro_ui::stores::mostro::nip78::check_p2p_terms_accepted().await
            {
                log::warn!("Failed to check Mostro terms: {e}");
            }
            MOSTRO_PREFS_LOAD_SEQ.fetch_add(1, Ordering::Release);
        })
    }

    fn start_prefs_subscription(&self) -> lifecycle::LocalBoxFuture<'static, ()> {
        Box::pin(async {
            use crate::stores::user_prefs::mostro_blob::MostroPrefsBlob;
            let _lock = MOSTRO_PREFS_SUB_LOCK.lock().await;
            crate::stores::user_prefs::sidecar::start_slot_subscription::<MostroPrefsBlob>().await;
        })
    }

    fn stop_prefs_subscription(&self) -> lifecycle::LocalBoxFuture<'static, ()> {
        Box::pin(async {
            use crate::stores::user_prefs::mostro_blob::MostroPrefsBlob;
            crate::stores::user_prefs::sidecar::stop_slot_subscription::<MostroPrefsBlob>().await;
        })
    }

    fn flush_prefs(&self) -> lifecycle::LocalBoxFuture<'static, ()> {
        Box::pin(async {
            use crate::stores::user_prefs::mostro_blob::MostroPrefsBlob;
            crate::stores::user_prefs::save::flush_slot::<MostroPrefsBlob>().await;
        })
    }

    fn reset_prefs_in_flight(&self) {
        use crate::stores::user_prefs::mostro_blob::MostroPrefsBlob;
        use crate::stores::user_prefs::PrefsBlob;
        crate::stores::user_prefs::save::reset_queue(MostroPrefsBlob::queue());
    }

    fn discard_prefs_pending(&self) {
        use crate::stores::user_prefs::mostro_blob::MostroPrefsBlob;
        use crate::stores::user_prefs::PrefsBlob;
        crate::stores::user_prefs::save::discard_queue(MostroPrefsBlob::queue());
    }

    fn enqueue_prefs(&self) -> lifecycle::LocalBoxFuture<'static, ()> {
        Box::pin(async {
            use crate::stores::user_prefs::mostro_blob::MostroPrefsBlob;
            crate::stores::user_prefs::sidecar::enqueue_from_signals::<MostroPrefsBlob>().await;
        })
    }

    fn publish_prefs_now(&self) -> lifecycle::LocalBoxFuture<'static, Result<(), String>> {
        Box::pin(async {
            use crate::stores::user_prefs::mostro_blob::MostroPrefsBlob;
            use crate::stores::user_prefs::PrefsBlob;
            let session_gen = crate::stores::auth_store::session_generation();
            if !crate::stores::user_prefs::sidecar::wait_for_slot_settled::<MostroPrefsBlob>(
                session_gen,
                std::time::Duration::from_secs(10),
            )
            .await
            {
                return Err(format!(
                    "Refusing to publish mostro prefs before initial NIP-78 load settles (state: {:?})",
                    crate::stores::user_prefs::MOSTRO_PREFS_LOAD_STATE.peek()
                ));
            }
            let blob = MostroPrefsBlob::try_snapshot()?;
            crate::stores::user_prefs::save::publish_now(blob).await
        })
    }

    fn legacy_load_failed(&self) -> bool {
        use crate::stores::ui::sidebar_store::Nip78LoadState;
        use crate::stores::user_prefs::MOSTRO_SLOT;
        !matches!(
            *MOSTRO_SLOT.load_state.peek(),
            Nip78LoadState::Loaded | Nip78LoadState::LoadedDefaults
        ) && matches!(
            *nostrblue_mostro_ui::stores::p2p_settings::MOSTRO_SETTINGS_STATE.peek(),
            Nip78LoadState::Failed(_)
        )
    }

    fn retry_failed_legacy_loads(&self) -> lifecycle::LocalBoxFuture<'static, ()> {
        Box::pin(async {
            use crate::stores::ui::sidebar_store::Nip78LoadState;
            use crate::stores::user_prefs::MOSTRO_SLOT;
            let applied = matches!(
                *MOSTRO_SLOT.load_state.peek(),
                Nip78LoadState::Loaded | Nip78LoadState::LoadedDefaults
            );
            if !applied
                && matches!(
                    *nostrblue_mostro_ui::stores::p2p_settings::MOSTRO_SETTINGS_STATE.peek(),
                    Nip78LoadState::Failed(_)
                )
            {
                let _ = nostrblue_mostro_ui::stores::p2p_settings::load_legacy_settings().await;
            }
        })
    }

    fn clear_memory(&self) {
        nostrblue_mostro_ui::stores::mostro::reset_mostro_memory();
        nostrblue_mostro_ui::stores::mostro::keys::clear_memory();
        *nostrblue_mostro_ui::stores::mostro::admin_keys::ADMIN_KEYS.write() = None;
    }

    fn reset_state_for_account(&self, pubkey: Option<&str>) {
        nostrblue_mostro_ui::stores::mostro::admin_keys::clear_for_account(pubkey);
        nostrblue_mostro_ui::stores::mostro::reset_mostro_state(pubkey);
    }

    fn apply_p2p_terms(&self, version: u32) {
        *nostrblue_mostro_ui::stores::mostro::nip78::P2P_TERMS_ACCEPTED.write() =
            Some(version >= 1);
        *nostrblue_mostro_ui::stores::mostro::nip78::P2P_TERMS_VERSION_ACCEPTED.write() =
            Some(version);
    }

    fn snapshot_p2p_terms(&self) -> Option<u32> {
        nostrblue_mostro_ui::stores::mostro::nip78::P2P_TERMS_VERSION_ACCEPTED
            .peek()
            .filter(|_| {
                *nostrblue_mostro_ui::stores::mostro::nip78::P2P_TERMS_ACCEPTED.peek()
                    == Some(true)
            })
    }
}

/// Per-session Mostro key & local-cache hydration. Safe to call repeatedly
/// across logout → re-login, Web Vault unlock, and account switches.
///
/// Keys MUST initialize before encrypted caches (`init_trades_from_cache`,
/// `p2p_settings::init_from_cache`, `notification_store::init_from_cache`) so
/// NIP-44 self-encrypted caches decrypt cleanly and legacy sensitive settings
/// are never scrubbed prematurely.
pub fn init_mostro_for_active_session() {
    let vault_info = crate::platform::secure_storage::web_vault_info();
    if !(vault_info.supported && vault_info.initialized && vault_info.locked) {
        nostrblue_mostro_ui::stores::mostro::init();
        nostrblue_mostro_ui::stores::mostro::admin_keys::init();
    }
    nostrblue_mostro_ui::stores::mostro::init_node_config_from_cache();
    nostrblue_mostro_ui::stores::mostro::init_trades_from_cache();
    nostrblue_mostro_ui::stores::mostro::init_restore_from_cache();
    nostrblue_mostro_ui::stores::p2p_settings::init_from_cache();
    nostrblue_mostro_ui::stores::mostro::notification_store::init_from_cache();
    nostrblue_mostro_ui::stores::mostro::chat_read_state::hydrate_unread_counts();
}

fn ensure_mostro_chunk_initialized() {
    MOSTRO_HOOKS_INIT.call_once(|| {
        nostrblue_mostro_ui::init();
        // Replay any cross-device synced Mostro mnemonic preserved by
        // `UserPrefsBlob::apply` BEFORE initializing encrypted caches and
        // spawning `load_and_migrate_prefs`, so `MostroPrefsBlob::open()` has
        // the right decryption keys on first try.
        if let Some(words) = crate::stores::user_prefs::blob::preserved_mostro_mnemonic()
            && nostrblue_mostro_ui::stores::mostro::keys::stored_mnemonic().as_deref()
                != Some(words.as_str())
            && let Err(e) = nostrblue_mostro_ui::stores::mostro::keys::restore_mnemonic(&words)
        {
            log::warn!("mostro_split: failed to replay preserved Mostro mnemonic: {e}");
        }
        init_mostro_for_active_session();
        if let Some(version) = crate::stores::user_prefs::blob::preserved_p2p_terms_accepted() {
            lifecycle::MostroRuntimePort::apply_p2p_terms(&MostroRuntimeImpl, version);
        }
        lifecycle::register_mostro_overlay_dismiss_hook(
            nostrblue_mostro_ui::stores::mostro::dismiss_topmost_mostro_overlay,
        );
        lifecycle::register_mostro_runtime_port(Arc::new(MostroRuntimeImpl));
        lifecycle::register_vertical_signal_reset_hook(|| {
            *nostrblue_mostro_ui::stores::mostro::admin_keys::ADMIN_KEYS.write() = None;
            nostrblue_mostro_ui::stores::mostro::reset_mostro_memory();
            *nostrblue_mostro_ui::stores::p2p_settings::MOSTRO_SETTINGS.write() =
                nostrblue_mostro_ui::stores::p2p_settings::MostroSettings::default();
            *nostrblue_mostro_ui::stores::p2p_settings::MOSTRO_SETTINGS_STATE.write() =
                crate::stores::ui::sidebar_store::Nip78LoadState::default();
        });
        // If the user is already authenticated and relays settled before this
        // chunk mounted lazily, coordinate with any active `run_post_login_init`
        // pipeline so we neither duplicate post-login init nor let `SettleOnExit`
        // overwrite `MOSTRO_SLOT` from `Loading` to `Failed` mid-flight.
        if crate::stores::auth_store::is_authenticated()
            && *crate::stores::nostr_client::HAS_SIGNER.peek()
            && *crate::stores::relay::USER_RELAYS_APPLIED.peek()
            && dioxus::core::Runtime::try_current().is_some()
        {
            use crate::stores::ui::sidebar_store::Nip78LoadState;
            use crate::stores::user_prefs::{migration, MOSTRO_SLOT};

            let session_gen = crate::stores::auth_store::session_generation();
            let post_login_active = migration::is_post_login_active_for(session_gen);
            let prefs_done = migration::is_post_login_prefs_done_for(session_gen);
            let handoff_done = migration::is_post_login_mostro_handoff_done_for(session_gen);

            if post_login_active && !prefs_done {
                // `run_post_login_init` has not yet reached the Mostro step in
                // `load_preferences()`; mark `MOSTRO_SLOT` loading (if pending)
                // and let the active pipeline drive prefs load,
                // `on_login_post_lists`, and `start_subscriptions` once.
                if matches!(*MOSTRO_SLOT.load_state.peek(), Nip78LoadState::Pending) {
                    *MOSTRO_SLOT.load_state.write() = Nip78LoadState::Loading;
                }
            } else if post_login_active && !handoff_done {
                // `load_preferences()` already passed its Mostro step, but
                // `login_post_lists()` has not completed yet. Kick off only
                // the prefs load now while holding `MostroLoadInFlightGuard`
                // so `SettleOnExit` cannot clobber `MOSTRO_SLOT` mid-flight;
                // `login_post_lists()` will drive `on_login_post_lists` and
                // `start_subscriptions` once.
                if matches!(*MOSTRO_SLOT.load_state.peek(), Nip78LoadState::Pending) {
                    *MOSTRO_SLOT.load_state.write() = Nip78LoadState::Loading;
                }
                let in_flight = migration::MostroLoadInFlightGuard::enter();
                let spawn_seq = MOSTRO_PREFS_LOAD_SEQ.load(Ordering::Acquire);
                crate::platform::spawn::spawn_forever_catch_unwind(
                    "mostro_lazy_prefs_bootstrap",
                    async move {
                        let _in_flight = in_flight;
                        if !crate::stores::auth_store::session_current(session_gen) {
                            return;
                        }
                        if MOSTRO_PREFS_LOAD_SEQ.load(Ordering::Acquire) == spawn_seq {
                            let port = MostroRuntimeImpl;
                            lifecycle::MostroRuntimePort::load_and_migrate_prefs(&port).await;
                        }
                    },
                );
            } else {
                // Post-login pipeline already finished (or passed its Mostro
                // handoff): run the full lazy bootstrap once for this session.
                if matches!(*MOSTRO_SLOT.load_state.peek(), Nip78LoadState::Pending) {
                    *MOSTRO_SLOT.load_state.write() = Nip78LoadState::Loading;
                }
                let in_flight = migration::MostroLoadInFlightGuard::enter();
                let spawn_seq = MOSTRO_PREFS_LOAD_SEQ.load(Ordering::Acquire);
                crate::platform::spawn::spawn_forever_catch_unwind(
                    "mostro_lazy_post_login_bootstrap",
                    async move {
                        let port = MostroRuntimeImpl;
                        if crate::stores::auth_store::session_current(session_gen)
                            && MOSTRO_PREFS_LOAD_SEQ.load(Ordering::Acquire) == spawn_seq
                        {
                            lifecycle::MostroRuntimePort::load_and_migrate_prefs(&port).await;
                        }
                        drop(in_flight);
                        if !crate::stores::auth_store::session_current(session_gen) {
                            return;
                        }
                        lifecycle::MostroRuntimePort::on_login_post_lists(&port, session_gen).await;
                        if !crate::stores::auth_store::session_current(session_gen) {
                            return;
                        }
                        lifecycle::MostroRuntimePort::start_prefs_subscription(&port).await;
                    },
                );
            }
        }
    });
}

#[cfg(test)]
pub fn ensure_mostro_chunk_initialized_for_test() {
    ensure_mostro_chunk_initialized();
}

/// Global background runtime mounted inside `Layout` only once Mostro is
/// activated (either via local Mostro state or visiting any `/mostro` route).
#[component]
fn MostroShellRuntimeInner() -> Element {
    use crate::stores::ui::notices::{self, UserNotice};

    nostrblue_mostro_ui::hooks::use_mostro_session::use_mostro_session();

    // Persist Mostro creation ledger to the unified NIP-78 p2p blob.
    {
        let ledger_version =
            *nostrblue_mostro_ui::stores::mostro::creation_ledger::CREATION_LEDGER_VERSION.read();
        use_effect(use_reactive(&ledger_version, move |version| {
            spawn(async move {
                let state = crate::stores::user_prefs::MOSTRO_PREFS_LOAD_STATE
                    .peek()
                    .clone();
                if !crate::stores::user_prefs::sidecar::version_watcher_allowed(
                    version,
                    crate::stores::auth_store::is_authenticated(),
                    &state,
                    "creation ledger → p2p blob",
                ) {
                    return;
                }
                let _ = crate::stores::user_prefs::sidecar::enqueue_mostro_from_signals().await;
            });
        }));
    }

    // Back up Mostro mnemonic to the main NIP-78 encrypted blob when keys change.
    {
        let keys_version =
            *nostrblue_mostro_ui::stores::mostro::keys::MOSTRO_KEYS_VERSION.read();
        use_effect(use_reactive(&keys_version, move |version| {
            spawn(async move {
                let state = crate::stores::user_prefs::USER_PREFS_STATE.peek().clone();
                if !crate::stores::user_prefs::sidecar::version_watcher_allowed(
                    version,
                    crate::stores::auth_store::is_authenticated(),
                    &state,
                    "Mostro keys → main blob",
                ) {
                    return;
                }
                let _ = crate::stores::user_prefs::sidecar::enqueue_main_from_signals().await;
            });
        }));
    }

    // Drain Mostro background trade alerts into the unified core toast queue.
    use_effect(move || {
        if nostrblue_mostro_ui::stores::mostro::MOSTRO_BACKGROUND_TOASTS
            .read()
            .is_empty()
        {
            return;
        }
        for (title, body) in nostrblue_mostro_ui::stores::mostro::drain_background_toasts() {
            notices::push_notice(UserNotice::TradeAlert { title, body });
        }
    });

    // Mirror unread counts and key-rotation blockers into core lightweight signals.
    use_effect(move || {
        let n = nostrblue_mostro_ui::stores::mostro::notification_store::unread_count_for_daemon(
            None,
        );
        let c = nostrblue_mostro_ui::stores::mostro::chat_read_state::total_unread_count();
        let total = n.saturating_add(c);
        if *lifecycle::MOSTRO_UNREAD_TOTAL.peek() != total {
            *lifecycle::MOSTRO_UNREAD_TOTAL.write() = total;
        }
    });
    use_effect(move || {
        let now = crate::platform::timestamp::now_secs() as i64;
        let all = nostrblue_mostro_ui::stores::mostro::trade_store::all_trades();
        let blocked = all
            .iter()
            .any(|t| !t.status.is_terminal() || t.has_unpaid_bond_claim(now));
        if *lifecycle::MOSTRO_HAS_BLOCKERS.peek() != blocked {
            *lifecycle::MOSTRO_HAS_BLOCKERS.write() = blocked;
        }
    });

    // Persistent Mostro session restore retry loop.
    let _mostro_restore = use_future(move || async move {
        use nostrblue_mostro_ui::stores::mostro::restore::RestoreStage;
        let mut failed_attempts = 0u32;
        loop {
            crate::platform::timer::sleep(std::time::Duration::from_secs(3)).await;
            if !*crate::stores::nostr_client::CLIENT_INITIALIZED.peek() {
                continue;
            }
            if nostrblue_mostro_ui::stores::mostro::try_get().is_none() {
                continue;
            }
            if nostrblue_mostro_ui::stores::mostro::try_get_node_config().is_none() {
                continue;
            }
            let stage = nostrblue_mostro_ui::stores::mostro::restore::RESTORE_STATE
                .peek()
                .stage;
            match stage {
                RestoreStage::Done => {
                    failed_attempts = 0;
                    crate::platform::timer::sleep(std::time::Duration::from_secs(5)).await;
                }
                RestoreStage::Idle => {
                    let relays_ready = crate::stores::relay::wait_for_user_relays(
                        std::time::Duration::from_secs(10),
                        "mostro_restore",
                    )
                    .await;
                    if !relays_ready {
                        continue;
                    }
                    if let Err(e) = nostrblue_mostro_ui::stores::mostro::request_restore().await {
                        log::warn!("Mostro restore failed: {e}");
                        let _ = nostrblue_mostro_ui::stores::mostro::restore::request_last_trade_index().await;
                    }
                }
                RestoreStage::Failed => {
                    let session_gen = crate::stores::auth_store::session_generation();
                    failed_attempts = failed_attempts.saturating_add(1);
                    let backoff_secs = std::cmp::min(
                        15u64.saturating_mul(2u64.saturating_pow(
                            failed_attempts.saturating_sub(1).min(5),
                        )),
                        300,
                    );
                    log::warn!(
                        "Mostro restore Failed (attempt {}); auto-retrying in {backoff_secs}s",
                        failed_attempts
                    );
                    crate::platform::timer::sleep(std::time::Duration::from_secs(backoff_secs))
                        .await;
                    if !crate::stores::auth_store::session_current(session_gen) {
                        failed_attempts = 0;
                        continue;
                    }
                    {
                        let mut s = nostrblue_mostro_ui::stores::mostro::restore::RESTORE_STATE
                            .write();
                        s.stage = RestoreStage::Idle;
                        s.last_error = None;
                        s.started_at = 0;
                    }
                }
                _ => {}
            }
        }
    });

    rsx! {
        nostrblue_mostro_ui::components::mostro::MostroBackgroundUpkeep {}
        nostrblue_mostro_ui::components::mostro_deeplink_handler::MostroDeepLinkHandler {}
    }
}

#[derive(Clone, PartialEq)]
pub enum MostroChunkArgs {
    EnsureInit,
    Home,
    OrderDetail { naddr: String },
    TradeDetail { order_id: String },
    CreateOrder {
        relist: Option<String>,
        currency: Option<String>,
    },
    MyTrades,
    NodeInfo,
    Notifications,
    AdminDisputes,
    AdminSolvers,
    AdminDisputeDetail { dispute_id: String },
    SettingsMostro,
    P2POrderViewer { naddr: String },
    P2POrderEmbed { event: nostr_sdk::prelude::Event },
    ShellRuntime,
    UrgentTradeBanner,
}

fn render_mostro_chunk(args: MostroChunkArgs) -> Element {
    ensure_mostro_chunk_initialized();
    match args {
        MostroChunkArgs::EnsureInit => rsx! {},
        MostroChunkArgs::Home => rsx! { nostrblue_mostro_ui::routes::mostro::MostroHome {} },
        MostroChunkArgs::OrderDetail { naddr } => {
            rsx! { nostrblue_mostro_ui::routes::mostro::MostroOrderDetail { naddr } }
        }
        MostroChunkArgs::TradeDetail { order_id } => {
            rsx! { nostrblue_mostro_ui::routes::mostro::MostroTradeDetail { order_id } }
        }
        MostroChunkArgs::CreateOrder { relist, currency } => {
            rsx! { nostrblue_mostro_ui::routes::mostro::MostroCreateOrder { relist, currency } }
        }
        MostroChunkArgs::MyTrades => {
            rsx! { nostrblue_mostro_ui::routes::mostro::MostroMyTrades {} }
        }
        MostroChunkArgs::NodeInfo => {
            rsx! { nostrblue_mostro_ui::routes::mostro::MostroNodeInfo {} }
        }
        MostroChunkArgs::Notifications => {
            rsx! { nostrblue_mostro_ui::routes::mostro::MostroNotifications {} }
        }
        MostroChunkArgs::AdminDisputes => {
            rsx! { nostrblue_mostro_ui::routes::mostro::MostroAdminDisputes {} }
        }
        MostroChunkArgs::AdminSolvers => {
            rsx! { nostrblue_mostro_ui::routes::mostro::MostroAdminSolvers {} }
        }
        MostroChunkArgs::AdminDisputeDetail { dispute_id } => {
            rsx! { nostrblue_mostro_ui::routes::mostro::MostroAdminDisputeDetail { dispute_id } }
        }
        MostroChunkArgs::SettingsMostro => {
            rsx! { nostrblue_mostro_ui::routes::settings_mostro::SettingsMostro {} }
        }
        MostroChunkArgs::P2POrderViewer { naddr } => {
            rsx! { nostrblue_mostro_ui::components::viewers::p2p_order_viewer::P2POrderViewer { naddr } }
        }
        MostroChunkArgs::P2POrderEmbed { event } => {
            if let Ok(order) = nostrblue_mostro_ui::utils::nip69::parse_p2p_order(&event) {
                rsx! {
                    div { onclick: move |e: MouseEvent| e.stop_propagation(),
                        nostrblue_mostro_ui::components::mostro::P2POrderCard { order }
                    }
                }
            } else {
                rsx! {}
            }
        }
        MostroChunkArgs::ShellRuntime => rsx! { MostroShellRuntimeInner {} },
        MostroChunkArgs::UrgentTradeBanner => {
            rsx! { nostrblue_mostro_ui::components::mostro::MostroUrgentTradeBanner {} }
        }
    }
}

crate::define_vertical_loader!(
    pub static MOSTRO_LOADER: MostroChunkArgs,
    module = "mostro",
    entry = render_mostro_chunk
);

/// Ensure the `mostro` split chunk is loaded and has registered `MostroRuntimePort`.
pub async fn ensure_mostro_loaded() -> bool {
    lifecycle::activate_mostro();
    if !MOSTRO_LOADER.load().await {
        return false;
    }
    let _ = MOSTRO_LOADER.try_call(MostroChunkArgs::EnsureInit);
    true
}

#[component]
pub fn MostroHome() -> Element {
    use_hook(lifecycle::activate_mostro);
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::Home, label: "Mostro P2P".to_string() } }
}
#[component]
pub fn MostroOrderDetail(naddr: String) -> Element {
    use_hook(lifecycle::activate_mostro);
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::OrderDetail { naddr }, label: "P2P Order".to_string() } }
}
#[component]
pub fn MostroTradeDetail(order_id: String) -> Element {
    use_hook(lifecycle::activate_mostro);
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::TradeDetail { order_id }, label: "P2P Trade".to_string() } }
}
#[component]
pub fn MostroCreateOrder(
    #[props(default)] relist: Option<String>,
    #[props(default)] currency: Option<String>,
) -> Element {
    use_hook(lifecycle::activate_mostro);
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::CreateOrder { relist, currency }, label: "Create P2P Order".to_string() } }
}
#[component]
pub fn MostroMyTrades() -> Element {
    use_hook(lifecycle::activate_mostro);
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::MyTrades, label: "My P2P Trades".to_string() } }
}
#[component]
pub fn MostroNodeInfo() -> Element {
    use_hook(lifecycle::activate_mostro);
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::NodeInfo, label: "Mostro Node".to_string() } }
}
#[component]
pub fn MostroNotifications() -> Element {
    use_hook(lifecycle::activate_mostro);
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::Notifications, label: "P2P Notifications".to_string() } }
}
#[component]
pub fn MostroAdminDisputes() -> Element {
    use_hook(lifecycle::activate_mostro);
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::AdminDisputes, label: "Mostro Disputes".to_string() } }
}
#[component]
pub fn MostroAdminSolvers() -> Element {
    use_hook(lifecycle::activate_mostro);
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::AdminSolvers, label: "Mostro Solvers".to_string() } }
}
#[component]
pub fn MostroAdminDisputeDetail(dispute_id: String) -> Element {
    use_hook(lifecycle::activate_mostro);
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::AdminDisputeDetail { dispute_id }, label: "Dispute Detail".to_string() } }
}
#[component]
pub fn SettingsMostro() -> Element {
    use_hook(lifecycle::activate_mostro);
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::SettingsMostro, label: "Mostro Settings".to_string() } }
}
#[component]
pub fn P2POrderViewerLazy(naddr: String) -> Element {
    use_hook(lifecycle::activate_mostro);
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::P2POrderViewer { naddr }, label: "P2P Order".to_string() } }
}
#[component]
pub fn P2POrderEmbedLazy(event: nostr_sdk::prelude::Event) -> Element {
    use_hook(lifecycle::activate_mostro);
    rsx! {
        LazyVerticalBoundary {
            loader: MOSTRO_LOADER,
            args: MostroChunkArgs::P2POrderEmbed { event },
            label: "P2P Order".to_string(),
            compact: true,
        }
    }
}
#[component]
pub fn MostroShellRuntimeLazy() -> Element {
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::ShellRuntime, label: "Mostro".to_string(), compact: true } }
}
#[component]
pub fn MostroUrgentTradeBannerLazy() -> Element {
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::UrgentTradeBanner, label: "Mostro".to_string(), compact: true } }
}
