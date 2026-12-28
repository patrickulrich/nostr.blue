//! Mostro P2P Exchange vertical route wrappers, lazy background shell runtime,
//! and coarse `wasm-split` boundary (`module = "mostro"`).
//!
//! All `/mostro/*` routes, `/settings/mostro`, `P2POrderViewer`, background
//! trade monitoring, session restore, and `MostroPrefsBlob` NIP-78 sync live
//! behind a single `MOSTRO_LOADER` split chunk so `nostrblue-mostro-ui`,
//! `nostrblue-mostro`, and `mostro-core` stay out of first-visit `main.wasm`
//! unless the user has local Mostro state or navigates to a Mostro surface.

use std::sync::{Arc, Once};

use dioxus::prelude::*;
use nostrblue_core::lifecycle;

use crate::components::lazy_vertical::LazyVerticalBoundary;

static MOSTRO_CHUNK_INIT: Once = Once::new();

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
            if crate::platform::secure_storage::get_secret(&scoped_mnemonic).is_some()
                || crate::platform::storage::get::<String>(&scoped_mnemonic).is_ok()
                || crate::platform::storage::get::<serde_json::Value>(&scoped_trades).is_ok()
            {
                return true;
            }
        }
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
pub fn reset_mostro_storage_lightweight(account_pubkey: Option<&str>) {
    let pk = account_pubkey
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| !p.is_empty());
    let _ = crate::platform::secure_storage::delete_secret("mostro_admin_nsec");
    let _ = crate::platform::storage::delete("mostro_admin_nsec");
    if let Some(ref pk) = pk {
        let admin_key = format!("mostro_admin_nsec_{pk}");
        let _ = crate::platform::secure_storage::delete_secret(&admin_key);
        let _ = crate::platform::storage::delete(&admin_key);
        let _ = crate::platform::storage::delete(&format!("mostro_trades_v2_{pk}"));
        let _ = crate::platform::storage::delete(&format!("nostr_blue_p2p_settings_{pk}"));
        let _ = crate::platform::storage::delete(&format!("mostro_notifications_v2_{pk}"));
    }
    for key in [
        "mostro_node_config",
        "mostro_trades_v1",
        "nostr_blue_p2p_settings",
        "mostro_p2p_terms_version",
        "mostro_restore_state",
        "mostro_notifications_v1",
    ] {
        let _ = crate::platform::storage::delete(key);
    }
}

/// Purge per-account Mostro storage keys directly without statically linking
/// `nostrblue-mostro-ui` into `main.wasm`.
pub fn purge_account_storage_lightweight(pubkey_hex: &str) {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    if pk.is_empty() {
        return;
    }
    let mnemonic_key = format!("mostro_mnemonic_{pk}");
    let trade_idx_key = format!("mostro_trade_index_{pk}");
    let privacy_key = format!("mostro_privacy_mode_{pk}");
    let _ = crate::platform::secure_storage::delete_secret(&mnemonic_key);
    let _ = crate::platform::storage::delete(&mnemonic_key);
    let _ = crate::platform::storage::delete(&trade_idx_key);
    let _ = crate::platform::storage::delete(&privacy_key);
}

struct MostroRuntimeImpl;

impl lifecycle::MostroRuntimePort for MostroRuntimeImpl {
    fn unregister_monitors(&self) -> lifecycle::LocalBoxFuture<'static, ()> {
        Box::pin(async {
            nostrblue_mostro_ui::stores::mostro::client::unregister_monitors().await;
        })
    }

    fn on_vault_unlock(&self) {
        nostrblue_mostro_ui::stores::mostro::init();
    }

    fn on_login_post_lists(&self, generation: u64) -> lifecycle::LocalBoxFuture<'static, ()> {
        Box::pin(async move {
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
            crate::platform::spawn::spawn_forever_catch_unwind(
                "mostro_notifications_refresh",
                async move {
                    let _ = nostrblue_mostro_ui::stores::mostro::notification_store::refresh_from_relays().await;
                },
            );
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
            use crate::stores::user_prefs::mostro_blob::MostroPrefsBlob;
            use crate::stores::user_prefs::MOSTRO_SLOT;

            let mostro = load_slot::<MostroPrefsBlob>().await;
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
            if let Err(e) =
                nostrblue_mostro_ui::stores::mostro::nip78::check_p2p_terms_accepted().await
            {
                log::warn!("Failed to check Mostro terms: {e}");
            }
        })
    }

    fn start_prefs_subscription(&self) -> lifecycle::LocalBoxFuture<'static, ()> {
        Box::pin(async {
            use crate::stores::user_prefs::mostro_blob::MostroPrefsBlob;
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

fn ensure_mostro_chunk_initialized() {
    MOSTRO_CHUNK_INIT.call_once(|| {
        nostrblue_mostro_ui::init();
        nostrblue_mostro_ui::stores::mostro::init_node_config_from_cache();
        nostrblue_mostro_ui::stores::mostro::init_trades_from_cache();
        nostrblue_mostro_ui::stores::mostro::init_restore_from_cache();
        nostrblue_mostro_ui::stores::p2p_settings::init_from_cache();
        let vault_info = crate::platform::secure_storage::web_vault_info();
        if !(vault_info.supported && vault_info.initialized && vault_info.locked) {
            nostrblue_mostro_ui::stores::mostro::init();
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
        // chunk mounted lazily, kick off Mostro prefs load + background monitor.
        if crate::stores::auth_store::is_authenticated()
            && *crate::stores::nostr_client::HAS_SIGNER.peek()
            && *crate::stores::relay::USER_RELAYS_APPLIED.peek()
            && dioxus::core::Runtime::try_current().is_some()
        {
            let session_gen = crate::stores::auth_store::session_generation();
            crate::platform::spawn::spawn_forever_catch_unwind(
                "mostro_lazy_post_login_bootstrap",
                async move {
                    let port = MostroRuntimeImpl;
                    lifecycle::MostroRuntimePort::load_and_migrate_prefs(&port).await;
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
                    .read()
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
                let state = crate::stores::user_prefs::USER_PREFS_STATE.read().clone();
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
        let active = !nostrblue_mostro_ui::stores::mostro::active_trades().is_empty();
        let unclaimed_bonds = nostrblue_mostro_ui::stores::mostro::all_trades_for_daemon()
            .into_iter()
            .any(|t| t.status.is_terminal() && t.needs_bond_payout && !t.bond_payout_accepted);
        let blocked = active || unclaimed_bonds;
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
    CreateOrder { relist: Option<String> },
    MyTrades,
    NodeInfo,
    Notifications,
    AdminDisputes,
    AdminSolvers,
    AdminDisputeDetail { dispute_id: String },
    SettingsMostro,
    P2POrderViewer { naddr: String },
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
        MostroChunkArgs::CreateOrder { relist } => {
            rsx! { nostrblue_mostro_ui::routes::mostro::MostroCreateOrder { relist } }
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
    lifecycle::activate_mostro();
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::Home, label: "Mostro P2P".to_string() } }
}
#[component]
pub fn MostroOrderDetail(naddr: String) -> Element {
    lifecycle::activate_mostro();
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::OrderDetail { naddr }, label: "P2P Order".to_string() } }
}
#[component]
pub fn MostroTradeDetail(order_id: String) -> Element {
    lifecycle::activate_mostro();
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::TradeDetail { order_id }, label: "P2P Trade".to_string() } }
}
#[component]
pub fn MostroCreateOrder(#[props(default)] relist: Option<String>) -> Element {
    lifecycle::activate_mostro();
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::CreateOrder { relist }, label: "Create P2P Order".to_string() } }
}
#[component]
pub fn MostroMyTrades() -> Element {
    lifecycle::activate_mostro();
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::MyTrades, label: "My P2P Trades".to_string() } }
}
#[component]
pub fn MostroNodeInfo() -> Element {
    lifecycle::activate_mostro();
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::NodeInfo, label: "Mostro Node".to_string() } }
}
#[component]
pub fn MostroNotifications() -> Element {
    lifecycle::activate_mostro();
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::Notifications, label: "P2P Notifications".to_string() } }
}
#[component]
pub fn MostroAdminDisputes() -> Element {
    lifecycle::activate_mostro();
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::AdminDisputes, label: "Mostro Disputes".to_string() } }
}
#[component]
pub fn MostroAdminSolvers() -> Element {
    lifecycle::activate_mostro();
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::AdminSolvers, label: "Mostro Solvers".to_string() } }
}
#[component]
pub fn MostroAdminDisputeDetail(dispute_id: String) -> Element {
    lifecycle::activate_mostro();
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::AdminDisputeDetail { dispute_id }, label: "Dispute Detail".to_string() } }
}
#[component]
pub fn SettingsMostro() -> Element {
    lifecycle::activate_mostro();
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::SettingsMostro, label: "Mostro Settings".to_string() } }
}
#[component]
pub fn P2POrderViewerLazy(naddr: String) -> Element {
    lifecycle::activate_mostro();
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::P2POrderViewer { naddr }, label: "P2P Order".to_string() } }
}
#[component]
pub fn MostroShellRuntimeLazy() -> Element {
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::ShellRuntime, label: "Mostro".to_string(), compact: true } }
}
#[component]
pub fn MostroUrgentTradeBannerLazy() -> Element {
    rsx! { LazyVerticalBoundary { loader: MOSTRO_LOADER, args: MostroChunkArgs::UrgentTradeBanner, label: "Mostro".to_string(), compact: true } }
}
