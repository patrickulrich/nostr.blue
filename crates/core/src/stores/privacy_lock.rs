//! Cross-platform device-local Privacy Lock store (`App`, `Messages`, `Wallet`, `KeyBackup`).
//!
//! Security & reactivity invariants:
//! - Device-local only: configuration, salted PBKDF2-HMAC-SHA256 credential hash,
//!   and anti-brute-force lockout counters live strictly in device storage and
//!   are NEVER published to Nostr relays or NIP-78 preference blobs.
//! - Zero-flash cold start: `init_privacy_lock_sync()` (and lazy first access of
//!   `is_scope_locked_sync` / `is_scope_locked_tracked` / `PRIVACY_LOCK_*`) loads
//!   state synchronously before the first route paints, starting all enabled
//!   scopes in the locked state (`None`).
//! - Per-scope isolation: unlocking one scope (`App`, `Messages`, `Wallet`, or
//!   `KeyBackup`) never unlocks any other independently enabled scope.
//! - Anti-brute-force exponential lockout: consecutive failed PIN/passphrase
//!   attempts trigger persisted cooldowns (`5 -> 30s`, `6 -> 60s`, `7 -> 120s`,
//!   `8+ -> 300s`).
//! - Account reset classification (`src/stores/account_reset.rs`):
//!   - `PRIVACY_LOCK_CONFIG`: device-local (`NOT_CLEARED_AT_LOGOUT`).
//!   - `PRIVACY_LOCK_STATE`: in-memory unlock session timestamps (`CLEARED_AT_LOGOUT`
//!     via `reset_in_memory_session_locks()`).

use crate::platform::privacy_lock::{self as platform_lock, PrivacyLockCredential};
use crate::platform::{secure_storage, storage, timestamp};
use crate::utils::zeroize_string::ZeroizeString;
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};
use std::sync::{LazyLock, RwLock};

const CONFIG_STORAGE_KEY: &str = "nostr_blue_privacy_lock_config_v1";
const LOCKOUT_STORAGE_KEY: &str = "nostr_blue_privacy_lock_lockout_v1";
const CREDENTIAL_STORAGE_KEY: &str = "nostr_blue_privacy_lock_cred_v1";

/// Allowed preset inactivity auto-lock timeouts in seconds:
/// `0` = immediate on background, `60` = 1 min, `300` = 5 min, `900` = 15 min, `1800` = 30 min.
pub const INACTIVITY_TIMEOUT_PRESETS_SECS: &[u64] = &[0, 60, 300, 900, 1800];

/// Default inactivity timeout in seconds (5 minutes).
pub const DEFAULT_INACTIVITY_TIMEOUT_SECS: u64 = 300;

/// Number of consecutive failed PIN attempts before exponential lockout engages.
pub const LOCKOUT_THRESHOLD_ATTEMPTS: u32 = 5;

/// Duration in seconds that a verified Privacy Lock settings authorization
/// stays valid for applying weakening configuration changes.
pub const SETTINGS_AUTH_WINDOW_SECS: u64 = 60;

fn default_true() -> bool {
    true
}

fn default_inactivity_timeout_secs() -> u64 {
    DEFAULT_INACTIVITY_TIMEOUT_SECS
}

/// Independent lockable application surfaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LockScope {
    App,
    Messages,
    Wallet,
    KeyBackup,
}

impl LockScope {
    pub const ALL: [Self; 4] = [Self::App, Self::Messages, Self::Wallet, Self::KeyBackup];

    pub fn label(self) -> &'static str {
        match self {
            Self::App => "App",
            Self::Messages => "Messages",
            Self::Wallet => "Wallet",
            Self::KeyBackup => "Key Backup",
        }
    }

    pub fn prompt_title(self) -> &'static str {
        match self {
            Self::App => "Unlock nostr.blue",
            Self::Messages => "Unlock Messages",
            Self::Wallet => "Unlock Wallet",
            Self::KeyBackup => "Unlock Key Backup",
        }
    }

    pub fn prompt_subtitle(self) -> &'static str {
        match self {
            Self::App => "Enter your PIN or passphrase to open nostr.blue.",
            Self::Messages => "Authenticate to view private messages.",
            Self::Wallet => "Authenticate to access wallets and payments.",
            Self::KeyBackup => "Authenticate to view or export private keys and recovery phrases.",
        }
    }
}

/// Persisted device-local Privacy Lock configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrivacyLockConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub use_biometrics: bool,
    #[serde(default = "default_true")]
    pub lock_app: bool,
    #[serde(default)]
    pub lock_messages: bool,
    #[serde(default)]
    pub lock_wallet: bool,
    #[serde(default)]
    pub lock_key_backup: bool,
    /// Auto-lock timeout in seconds (`0` = immediate on background, `60`, `300`, `900`, `1800`).
    #[serde(default = "default_inactivity_timeout_secs")]
    pub inactivity_timeout_secs: u64,
    #[serde(default = "default_true")]
    pub lock_on_background: bool,
}

impl Default for PrivacyLockConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            use_biometrics: false,
            lock_app: true,
            lock_messages: false,
            lock_wallet: false,
            lock_key_backup: false,
            inactivity_timeout_secs: DEFAULT_INACTIVITY_TIMEOUT_SECS,
            lock_on_background: true,
        }
    }
}

impl PrivacyLockConfig {
    /// Returns `true` when Privacy Lock is enabled and `scope` is configured to lock.
    pub fn is_scope_enabled(&self, scope: LockScope) -> bool {
        if !self.enabled {
            return false;
        }
        match scope {
            LockScope::App => self.lock_app,
            LockScope::Messages => self.lock_messages,
            LockScope::Wallet => self.lock_wallet,
            LockScope::KeyBackup => self.lock_key_backup,
        }
    }

    /// Returns `true` when at least one lock scope is checked.
    pub fn has_any_scope_enabled(&self) -> bool {
        self.lock_app || self.lock_messages || self.lock_wallet || self.lock_key_backup
    }
}

/// Returns `true` when changing from `prev` to `next` weakens active Privacy
/// Lock protection (or alters the biometric authentication surface) and
/// therefore requires recent credential verification.
pub fn config_change_weakens_protection(
    prev: &PrivacyLockConfig,
    next: &PrivacyLockConfig,
) -> bool {
    if !prev.enabled {
        return false;
    }
    if !next.enabled {
        return true;
    }
    if (prev.lock_app && !next.lock_app)
        || (prev.lock_messages && !next.lock_messages)
        || (prev.lock_wallet && !next.lock_wallet)
        || (prev.lock_key_backup && !next.lock_key_backup)
    {
        return true;
    }
    if prev.use_biometrics != next.use_biometrics {
        return true;
    }
    if prev.lock_on_background && !next.lock_on_background {
        return true;
    }
    if prev.inactivity_timeout_secs != next.inactivity_timeout_secs {
        // Only shortening a positive foreground timeout strictly strengthens
        // protection. Increasing the timeout, moving off `0` ("Immediate" on
        // background), or moving from a positive timeout to `0` (disabling
        // foreground inactivity expiry) requires verification.
        let strictly_tighter = prev.inactivity_timeout_secs > 0
            && next.inactivity_timeout_secs > 0
            && next.inactivity_timeout_secs < prev.inactivity_timeout_secs;
        if !strictly_tighter {
            return true;
        }
    }
    false
}

/// Persisted anti-brute-force failure counter and lockout deadline.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockoutState {
    #[serde(default)]
    pub failed_attempts: u32,
    #[serde(default)]
    pub locked_until_unix_secs: u64,
}

impl LockoutState {
    /// Remaining lockout cooldown in seconds at `now_secs` (`0` when not throttled).
    pub fn remaining_secs(self, now_secs: u64) -> u64 {
        self.locked_until_unix_secs.saturating_sub(now_secs)
    }
}

/// Compute exponential anti-brute-force lockout duration in seconds for a
/// consecutive failure count:
/// - `0..=4` failures -> `0s`
/// - `5` failures -> `30s`
/// - `6` failures -> `60s`
/// - `7` failures -> `120s`
/// - `8+` failures -> `300s`
pub fn lockout_duration_secs(failed_attempts: u32) -> u64 {
    match failed_attempts {
        0..=4 => 0,
        5 => 30,
        6 => 60,
        7 => 120,
        _ => 300,
    }
}

/// Flat in-memory unlock state tracked reactively via [`PRIVACY_LOCK_STATE`].
///
/// Uses explicit per-scope fields (never a `HashMap`/`BTreeMap`/`LruCache`) so
/// `GlobalSignal` reactivity stays compact and compliant with store guardrails.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrivacyLockState {
    pub app_unlocked_at_secs: Option<u64>,
    pub messages_unlocked_at_secs: Option<u64>,
    pub wallet_unlocked_at_secs: Option<u64>,
    pub key_backup_unlocked_at_secs: Option<u64>,
    pub last_activity_secs: u64,
    pub lockout: LockoutState,
    pub initialized: bool,
}

impl PrivacyLockState {
    pub fn unlocked_at(self, scope: LockScope) -> Option<u64> {
        match scope {
            LockScope::App => self.app_unlocked_at_secs,
            LockScope::Messages => self.messages_unlocked_at_secs,
            LockScope::Wallet => self.wallet_unlocked_at_secs,
            LockScope::KeyBackup => self.key_backup_unlocked_at_secs,
        }
    }

    pub fn set_unlocked_at(&mut self, scope: LockScope, ts: Option<u64>) {
        match scope {
            LockScope::App => self.app_unlocked_at_secs = ts,
            LockScope::Messages => self.messages_unlocked_at_secs = ts,
            LockScope::Wallet => self.wallet_unlocked_at_secs = ts,
            LockScope::KeyBackup => self.key_backup_unlocked_at_secs = ts,
        }
    }

    pub fn has_any_unlocked_scope(self) -> bool {
        self.app_unlocked_at_secs.is_some()
            || self.messages_unlocked_at_secs.is_some()
            || self.wallet_unlocked_at_secs.is_some()
            || self.key_backup_unlocked_at_secs.is_some()
    }

    pub fn clear_all_unlocks(&mut self) {
        self.app_unlocked_at_secs = None;
        self.messages_unlocked_at_secs = None;
        self.wallet_unlocked_at_secs = None;
        self.key_backup_unlocked_at_secs = None;
        self.last_activity_secs = 0;
    }
}

/// Device-local Privacy Lock settings (`NOT_CLEARED_AT_LOGOUT` in `account_reset.rs`).
pub static PRIVACY_LOCK_CONFIG: GlobalSignal<PrivacyLockConfig> = Signal::global(|| {
    ensure_initialized_sync();
    snapshot_config_and_state().0
});

/// In-memory Privacy Lock unlock session timestamps (`CLEARED_AT_LOGOUT` in `account_reset.rs`).
pub static PRIVACY_LOCK_STATE: GlobalSignal<PrivacyLockState> = Signal::global(|| {
    ensure_initialized_sync();
    snapshot_config_and_state().1
});

/// Pure deterministic Privacy Lock engine shared by the process singleton and unit tests.
#[derive(Clone, Debug, Default)]
struct PrivacyLockEngine {
    config: PrivacyLockConfig,
    state: PrivacyLockState,
    credential: Option<PrivacyLockCredential>,
    settings_auth_granted_at_secs: Option<u64>,
}

impl PrivacyLockEngine {
    fn evaluate_scope_locked(&self, scope: LockScope, now_secs: u64) -> bool {
        evaluate_scope_locked(&self.config, &self.state, scope, now_secs)
    }

    fn should_redact_notifications(&self, now_secs: u64) -> bool {
        should_redact_notifications(&self.config, &self.state, now_secs)
    }

    fn remaining_lockout_secs(&self, now_secs: u64) -> u64 {
        self.state.lockout.remaining_secs(now_secs)
    }

    fn seconds_until_scope_expiry(&self, scope: LockScope, now_secs: u64) -> u64 {
        if !self.config.is_scope_enabled(scope) || self.config.inactivity_timeout_secs == 0 {
            return 0;
        }
        let Some(unlocked_at) = self.state.unlocked_at(scope) else {
            return 0;
        };
        if now_secs < unlocked_at {
            return 0;
        }
        let reference = self.state.last_activity_secs.max(unlocked_at);
        let deadline = reference.saturating_add(self.config.inactivity_timeout_secs);
        deadline.saturating_sub(now_secs)
    }

    /// Clear any unlocked scopes whose inactivity window has elapsed.
    /// Returns `true` if at least one scope transitioned from unlocked to locked.
    fn sweep_expired_scopes(&mut self, now_secs: u64) -> bool {
        let mut changed = false;
        for scope in LockScope::ALL {
            if self.state.unlocked_at(scope).is_some()
                && self.evaluate_scope_locked(scope, now_secs)
            {
                self.state.set_unlocked_at(scope, None);
                changed = true;
            }
        }
        if !self.state.has_any_unlocked_scope() {
            self.state.last_activity_secs = 0;
        }
        changed
    }

    /// Record user interaction at `now_secs`.
    ///
    /// Sweeps expired unlocks FIRST so an interaction arriving after the
    /// inactivity deadline locks the expired scope instead of reviving it.
    /// Returns `true` if any scope expired and UI signals must refresh.
    fn record_activity(&mut self, now_secs: u64) -> bool {
        if !self.config.enabled || !self.state.has_any_unlocked_scope() {
            return false;
        }
        let expired = self.sweep_expired_scopes(now_secs);
        if self.state.has_any_unlocked_scope() && now_secs > self.state.last_activity_secs {
            self.state.last_activity_secs = now_secs;
        }
        expired
    }

    fn lock_all(&mut self) {
        self.state.clear_all_unlocks();
        self.settings_auth_granted_at_secs = None;
    }

    fn lock_on_background_if_enabled(&mut self) -> bool {
        if !self.config.enabled {
            return false;
        }
        if self.config.lock_on_background || self.config.inactivity_timeout_secs == 0 {
            self.state.clear_all_unlocks();
            self.settings_auth_granted_at_secs = None;
            return true;
        }
        false
    }

    fn has_valid_settings_auth(&self, now_secs: u64) -> bool {
        let Some(granted_at) = self.settings_auth_granted_at_secs else {
            return false;
        };
        now_secs >= granted_at && now_secs.saturating_sub(granted_at) < SETTINGS_AUTH_WINDOW_SECS
    }

    fn grant_settings_auth(&mut self, now_secs: u64) {
        self.settings_auth_granted_at_secs = Some(now_secs);
        self.state.lockout = LockoutState::default();
    }

    fn clear_settings_auth(&mut self) {
        self.settings_auth_granted_at_secs = None;
    }

    fn apply_settings_verification_outcome(
        &mut self,
        valid: bool,
        now_secs: u64,
    ) -> (Result<(), String>, bool) {
        let remaining = self.remaining_lockout_secs(now_secs);
        if remaining > 0 {
            return (
                Err(format!(
                    "Too many failed attempts. Try again in {remaining}s."
                )),
                false,
            );
        }
        if valid {
            let had_lockout = self.state.lockout != LockoutState::default();
            self.grant_settings_auth(now_secs);
            (Ok(()), had_lockout)
        } else {
            let err = self.record_failed_attempt(now_secs);
            (Err(err), true)
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn verify_and_authorize_settings_secret(
        &mut self,
        secret: &str,
        now_secs: u64,
    ) -> (Result<(), String>, bool) {
        let remaining = self.remaining_lockout_secs(now_secs);
        if remaining > 0 {
            return (
                Err(format!(
                    "Too many failed attempts. Try again in {remaining}s."
                )),
                false,
            );
        }
        let Some(cred) = self.credential.as_ref() else {
            return (
                Err("Privacy Lock credential is missing on this device.".to_string()),
                false,
            );
        };
        let valid = platform_lock::verify_pin_or_passphrase(secret, cred);
        self.apply_settings_verification_outcome(valid, now_secs)
    }

    fn mark_scope_unlocked(&mut self, scope: LockScope, now_secs: u64) {
        self.state.set_unlocked_at(scope, Some(now_secs));
        self.state.last_activity_secs = self.state.last_activity_secs.max(now_secs);
        self.state.lockout = LockoutState::default();
    }

    /// Apply a completed credential verification result (`valid == true/false`),
    /// updating exponential lockout state on failure or unlocking `scope` on success.
    ///
    /// Returns `(result, lockout_changed)`.
    fn apply_secret_verification_outcome(
        &mut self,
        scope: LockScope,
        valid: bool,
        now_secs: u64,
    ) -> (Result<(), String>, bool) {
        let remaining = self.remaining_lockout_secs(now_secs);
        if remaining > 0 {
            return (
                Err(format!(
                    "Too many failed attempts. Try again in {remaining}s."
                )),
                false,
            );
        }

        if valid {
            let had_lockout = self.state.lockout != LockoutState::default();
            self.mark_scope_unlocked(scope, now_secs);
            (Ok(()), had_lockout)
        } else {
            let err = self.record_failed_attempt(now_secs);
            (Err(err), true)
        }
    }

    fn record_failed_attempt(&mut self, now_secs: u64) -> String {
        self.state.lockout.failed_attempts = self.state.lockout.failed_attempts.saturating_add(1);
        let penalty = lockout_duration_secs(self.state.lockout.failed_attempts);
        if penalty > 0 {
            self.state.lockout.locked_until_unix_secs = now_secs.saturating_add(penalty);
            format!(
                "Incorrect PIN or passphrase. Too many attempts — try again in {penalty}s."
            )
        } else {
            self.state.lockout.locked_until_unix_secs = 0;
            let remaining_tries =
                LOCKOUT_THRESHOLD_ATTEMPTS.saturating_sub(self.state.lockout.failed_attempts);
            format!(
                "Incorrect PIN or passphrase ({remaining_tries} attempt{} left before cooldown).",
                if remaining_tries == 1 { "" } else { "s" }
            )
        }
    }

    fn verify_and_unlock_secret(
        &mut self,
        scope: LockScope,
        secret: &str,
        now_secs: u64,
    ) -> (Result<(), String>, bool) {
        if !self.config.is_scope_enabled(scope) {
            return (Ok(()), false);
        }
        let remaining = self.remaining_lockout_secs(now_secs);
        if remaining > 0 {
            return (
                Err(format!(
                    "Too many failed attempts. Try again in {remaining}s."
                )),
                false,
            );
        }
        let Some(cred) = self.credential.as_ref() else {
            return (
                Err("Privacy Lock credential is missing on this device.".to_string()),
                false,
            );
        };
        let valid = platform_lock::verify_pin_or_passphrase(secret, cred);
        self.apply_secret_verification_outcome(scope, valid, now_secs)
    }

    fn apply_config_update_checked(
        &mut self,
        next: PrivacyLockConfig,
        now_secs: u64,
    ) -> Result<(), String> {
        if config_change_weakens_protection(&self.config, &next)
            && !self.has_valid_settings_auth(now_secs)
        {
            return Err(
                "Authentication is required before weakening Privacy Lock settings.".to_string(),
            );
        }
        self.apply_config_update(next, now_secs);
        Ok(())
    }

    fn apply_config_update(&mut self, mut next: PrivacyLockConfig, now_secs: u64) {
        if next.enabled && self.credential.is_none() {
            next.enabled = false;
        }
        let prev = self.config.clone();
        self.config = next;
        if !self.config.enabled {
            self.state.clear_all_unlocks();
            return;
        }
        for scope in LockScope::ALL {
            if !self.config.is_scope_enabled(scope) || !prev.is_scope_enabled(scope) {
                self.state.set_unlocked_at(scope, None);
            }
        }
        self.sweep_expired_scopes(now_secs);
    }
}

static ENGINE: LazyLock<RwLock<PrivacyLockEngine>> =
    LazyLock::new(|| RwLock::new(PrivacyLockEngine::default()));

/// Pure evaluation of whether `scope` is currently locked at `now_secs`.
pub fn evaluate_scope_locked(
    config: &PrivacyLockConfig,
    state: &PrivacyLockState,
    scope: LockScope,
    now_secs: u64,
) -> bool {
    if !config.is_scope_enabled(scope) {
        return false;
    }
    let Some(unlocked_at) = state.unlocked_at(scope) else {
        return true;
    };
    // Fail closed if wall clock moved backward past the unlock timestamp.
    if now_secs < unlocked_at {
        return true;
    }
    if config.inactivity_timeout_secs == 0 {
        // `0` = immediate on background: stays unlocked while foreground active
        // until `lock_on_background_if_enabled()` or manual lock fires.
        return false;
    }
    let reference = state.last_activity_secs.max(unlocked_at);
    now_secs.saturating_sub(reference) >= config.inactivity_timeout_secs
}

/// Returns `true` when Android notifications should redact message previews and
/// disable inline `RemoteInput` actions.
pub fn should_redact_notifications(
    config: &PrivacyLockConfig,
    state: &PrivacyLockState,
    now_secs: u64,
) -> bool {
    if !config.enabled {
        return false;
    }
    evaluate_scope_locked(config, state, LockScope::App, now_secs)
        || evaluate_scope_locked(config, state, LockScope::Messages, now_secs)
}

fn load_credential_from_storage() -> Option<PrivacyLockCredential> {
    if let Ok(cred) = storage::get::<PrivacyLockCredential>(CREDENTIAL_STORAGE_KEY) {
        return Some(cred);
    }
    if let Some(raw) = secure_storage::get_secret(CREDENTIAL_STORAGE_KEY)
        && let Ok(cred) = serde_json::from_str::<PrivacyLockCredential>(&raw)
    {
        return Some(cred);
    }
    None
}

fn persist_credential(cred: &PrivacyLockCredential) -> Result<(), String> {
    storage::set(CREDENTIAL_STORAGE_KEY, cred)?;
    if let Ok(json) = serde_json::to_string(cred)
        && let Err(e) = secure_storage::set_secret(CREDENTIAL_STORAGE_KEY, &json)
    {
        log::debug!("Privacy Lock secure_storage mirror skipped: {e}");
    }
    let _ = storage::flush();
    Ok(())
}

fn delete_credential_from_storage() {
    let _ = storage::delete(CREDENTIAL_STORAGE_KEY);
    let _ = secure_storage::delete_secret(CREDENTIAL_STORAGE_KEY);
}

fn persist_config(config: &PrivacyLockConfig) {
    if let Err(e) = storage::set(CONFIG_STORAGE_KEY, config) {
        log::warn!("Failed to persist Privacy Lock config: {e}");
    }
    let _ = storage::flush();
}

fn persist_lockout(lockout: LockoutState) {
    if let Err(e) = storage::set(LOCKOUT_STORAGE_KEY, &lockout) {
        log::warn!("Failed to persist Privacy Lock lockout state: {e}");
    }
    let _ = storage::flush();
}

fn snapshot_config_and_state() -> (PrivacyLockConfig, PrivacyLockState) {
    let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
    (guard.config.clone(), guard.state)
}

fn snapshot_last_activity_secs() -> u64 {
    let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
    guard.state.last_activity_secs
}

fn mirror_signals(config: PrivacyLockConfig, state: PrivacyLockState) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let config_changed = *PRIVACY_LOCK_CONFIG.peek() != config;
    if config_changed {
        *PRIVACY_LOCK_CONFIG.write() = config;
    }
    let state_changed = *PRIVACY_LOCK_STATE.peek() != state;
    if state_changed {
        *PRIVACY_LOCK_STATE.write() = state;
    }
}

fn sync_redaction(config: &PrivacyLockConfig, state: &PrivacyLockState, now_secs: u64) {
    let redact = should_redact_notifications(config, state, now_secs);
    platform_lock::sync_android_lock_redaction_flag(redact);
}

fn ensure_initialized_sync() {
    let already_init = {
        let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
        guard.state.initialized
    };
    if !already_init {
        init_privacy_lock_sync();
    }
}

/// Synchronously hydrate Privacy Lock configuration, credential verifier, and
/// lockout state from device-local storage BEFORE the first route content paints.
///
/// Always begins with all protected scopes locked so cold-start deep links
/// never flash unlocked content.
pub fn init_privacy_lock_sync() {
    let loaded_config = storage::get::<PrivacyLockConfig>(CONFIG_STORAGE_KEY).unwrap_or_default();
    let loaded_lockout = storage::get::<LockoutState>(LOCKOUT_STORAGE_KEY).unwrap_or_default();
    let loaded_cred = load_credential_from_storage();
    let now = timestamp::now_secs();

    let (config, state) = {
        let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
        guard.config = loaded_config;
        guard.credential = loaded_cred;
        guard.settings_auth_granted_at_secs = None;
        guard.state = PrivacyLockState {
            app_unlocked_at_secs: None,
            messages_unlocked_at_secs: None,
            wallet_unlocked_at_secs: None,
            key_backup_unlocked_at_secs: None,
            last_activity_secs: 0,
            lockout: loaded_lockout,
            initialized: true,
        };
        (guard.config.clone(), guard.state)
    };

    mirror_signals(config.clone(), state);
    sync_redaction(&config, &state, now);
}

/// Non-reactive synchronous check for whether `scope` is currently locked.
pub fn is_scope_locked_sync(scope: LockScope) -> bool {
    ensure_initialized_sync();
    let now = timestamp::now_secs();
    let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
    guard.evaluate_scope_locked(scope, now)
}

/// Reactive Dioxus check for whether `scope` is currently locked.
///
/// Subscribes the calling component to both [`PRIVACY_LOCK_CONFIG`] and
/// [`PRIVACY_LOCK_STATE`].
pub fn is_scope_locked_tracked(scope: LockScope) -> bool {
    ensure_initialized_sync();
    let config = PRIVACY_LOCK_CONFIG.read().clone();
    let mut state = *PRIVACY_LOCK_STATE.read();
    let live_activity = snapshot_last_activity_secs();
    if live_activity > state.last_activity_secs {
        state.last_activity_secs = live_activity;
    }
    evaluate_scope_locked(&config, &state, scope, timestamp::now_secs())
}

/// Returns `true` when a Privacy Lock PIN/passphrase credential is configured on
/// this device.
pub fn has_credential() -> bool {
    ensure_initialized_sync();
    let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
    guard.credential.is_some()
}

/// Seconds remaining until `scope`'s inactivity timeout expires (`0` if already
/// locked, disabled, or immediate-on-background mode).
pub fn seconds_until_scope_expiry(scope: LockScope) -> u64 {
    ensure_initialized_sync();
    let now = timestamp::now_secs();
    let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
    guard.seconds_until_scope_expiry(scope, now)
}

/// Sweep any scopes whose inactivity window has elapsed, updating reactive
/// signals and the Android notification redaction flag if anything locked.
pub fn check_inactivity_expiry() -> bool {
    ensure_initialized_sync();
    let now = timestamp::now_secs();
    let changed_snapshot = {
        let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
        if guard.sweep_expired_scopes(now) {
            Some((guard.config.clone(), guard.state))
        } else {
            None
        }
    };
    if let Some((config, state)) = changed_snapshot {
        mirror_signals(config.clone(), state);
        sync_redaction(&config, &state, now);
        true
    } else {
        false
    }
}

/// Record user interaction to keep active inactivity windows alive.
///
/// Fast-paths without acquiring a write lock when Privacy Lock is disabled,
/// all scopes are already locked, or the timestamp is unchanged within the
/// current second. Always expires overdue scopes BEFORE advancing activity.
pub fn record_user_activity() {
    ensure_initialized_sync();
    let now = timestamp::now_secs();
    {
        let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
        if !guard.config.enabled || !guard.state.has_any_unlocked_scope() {
            return;
        }
        if now <= guard.state.last_activity_secs {
            return;
        }
    }

    let expired_snapshot = {
        let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
        if guard.record_activity(now) {
            Some((guard.config.clone(), guard.state))
        } else {
            None
        }
    };
    if let Some((config, state)) = expired_snapshot {
        mirror_signals(config.clone(), state);
        sync_redaction(&config, &state, now);
    }
}

/// Immediately lock every configured scope and sync Android notification redaction.
pub fn lock_all_scopes() {
    ensure_initialized_sync();
    let now = timestamp::now_secs();
    let (config, state) = {
        let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
        guard.lock_all();
        (guard.config.clone(), guard.state)
    };
    mirror_signals(config.clone(), state);
    sync_redaction(&config, &state, now);
}

/// Re-lock all scopes when the application moves to the background, if enabled
/// (`lock_on_background == true` or `inactivity_timeout_secs == 0`).
pub fn lock_on_background_if_enabled() {
    ensure_initialized_sync();
    let now = timestamp::now_secs();
    let locked_snapshot = {
        let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
        if guard.lock_on_background_if_enabled() {
            Some((guard.config.clone(), guard.state))
        } else {
            None
        }
    };
    if let Some((config, state)) = locked_snapshot {
        mirror_signals(config.clone(), state);
        sync_redaction(&config, &state, now);
    }
}

/// Pure in-memory session lock reset for `account_reset::reset_account_signals()`.
///
/// Clears all unlocked scope timestamps without touching disk storage, lockout
/// state, or device-local `PRIVACY_LOCK_CONFIG`.
pub fn reset_in_memory_session_locks() {
    let (config, state) = {
        let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
        guard.lock_all();
        (guard.config.clone(), guard.state)
    };
    mirror_signals(config, state);
}

/// Returns `true` when Android notifications should currently redact DM previews.
pub fn should_redact_notifications_sync() -> bool {
    ensure_initialized_sync();
    let now = timestamp::now_secs();
    let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
    guard.should_redact_notifications(now)
}

/// Remaining seconds in an active anti-brute-force lockout window (`0` when ready).
pub fn remaining_lockout_secs() -> u64 {
    ensure_initialized_sync();
    let now = timestamp::now_secs();
    let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
    guard.remaining_lockout_secs(now)
}

/// Verify `secret` against the stored PBKDF2-HMAC-SHA256 credential, enforce
/// exponential lockout, unlock `scope` on success, and sync Android redaction.
pub fn unlock_with_secret(scope: LockScope, secret: &str) -> Result<(), String> {
    ensure_initialized_sync();
    let now = timestamp::now_secs();
    let (res, lockout_changed, config, state) = {
        let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
        let (res, lockout_changed) = guard.verify_and_unlock_secret(scope, secret, now);
        (res, lockout_changed, guard.config.clone(), guard.state)
    };
    if lockout_changed {
        persist_lockout(state.lockout);
    }
    mirror_signals(config.clone(), state);
    if res.is_ok() {
        sync_redaction(&config, &state, now);
    }
    res
}

/// Async non-blocking variant of [`unlock_with_secret`] for UI unlock forms.
///
/// Offloads the 600,000-iteration PBKDF2-HMAC-SHA256 derivation onto
/// `tokio::task::spawn_blocking` on native targets and yields one frame on Web
/// WASM so loading indicators paint before derivation runs.
pub async fn unlock_with_secret_async(
    scope: LockScope,
    secret: ZeroizeString,
) -> Result<(), String> {
    ensure_initialized_sync();
    let now = timestamp::now_secs();
    let cred = {
        let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
        if !guard.config.is_scope_enabled(scope) {
            return Ok(());
        }
        let rem = guard.remaining_lockout_secs(now);
        if rem > 0 {
            return Err(format!("Too many failed attempts. Try again in {rem}s."));
        }
        match guard.credential.clone() {
            Some(c) => c,
            None => {
                return Err("Privacy Lock credential is missing on this device.".to_string());
            }
        }
    };

    #[cfg(feature = "native")]
    let valid = tokio::task::spawn_blocking(move || {
        let ok = platform_lock::verify_pin_or_passphrase(&secret, &cred);
        drop(secret);
        ok
    })
    .await
    .map_err(|e| format!("Privacy Lock verification task failed: {e}"))?;

    #[cfg(not(feature = "native"))]
    let valid = {
        crate::platform::timer::sleep_ms(10).await;
        let ok = platform_lock::verify_pin_or_passphrase(&secret, &cred);
        drop(secret);
        ok
    };

    let finish_now = timestamp::now_secs();
    let (res, lockout_changed, config, state) = {
        let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
        let (res, lockout_changed) =
            guard.apply_secret_verification_outcome(scope, valid, finish_now);
        (res, lockout_changed, guard.config.clone(), guard.state)
    };
    if lockout_changed {
        persist_lockout(state.lockout);
    }
    mirror_signals(config.clone(), state);
    if res.is_ok() {
        sync_redaction(&config, &state, finish_now);
    }
    res
}

/// Authenticate via native biometrics / device credential and unlock `scope`.
pub fn unlock_with_biometrics(scope: LockScope) -> Result<(), String> {
    ensure_initialized_sync();
    {
        let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
        if !guard.config.is_scope_enabled(scope) {
            return Ok(());
        }
        if !guard.config.use_biometrics {
            return Err("Biometric unlock is not enabled in Privacy Lock settings.".to_string());
        }
    }
    if !platform_lock::is_biometric_available() {
        return Err("Biometric authentication is not available on this device.".to_string());
    }
    let authed =
        platform_lock::authenticate_biometric(scope.prompt_title(), scope.prompt_subtitle())?;
    apply_biometric_outcome(scope, authed)
}

/// Async non-blocking variant of [`unlock_with_biometrics`] for UI buttons.
pub async fn unlock_with_biometrics_async(scope: LockScope) -> Result<(), String> {
    ensure_initialized_sync();
    {
        let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
        if !guard.config.is_scope_enabled(scope) {
            return Ok(());
        }
        if !guard.config.use_biometrics {
            return Err("Biometric unlock is not enabled in Privacy Lock settings.".to_string());
        }
    }
    if !platform_lock::is_biometric_available() {
        return Err("Biometric authentication is not available on this device.".to_string());
    }
    let authed = platform_lock::authenticate_biometric_async(
        scope.prompt_title().to_string(),
        scope.prompt_subtitle().to_string(),
    )
    .await?;
    apply_biometric_outcome(scope, authed)
}

fn apply_biometric_outcome(scope: LockScope, authed: bool) -> Result<(), String> {
    if !authed {
        return Err("Biometric authentication was cancelled or did not succeed.".to_string());
    }
    let now = timestamp::now_secs();
    let (had_lockout, config, state) = {
        let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
        let had_lockout = guard.state.lockout != LockoutState::default();
        guard.mark_scope_unlocked(scope, now);
        (had_lockout, guard.config.clone(), guard.state)
    };
    if had_lockout {
        persist_lockout(state.lockout);
    }
    mirror_signals(config.clone(), state);
    sync_redaction(&config, &state, now);
    Ok(())
}

fn commit_configured_credential(
    cred: PrivacyLockCredential,
    config: PrivacyLockConfig,
    unlock_app_session: bool,
) -> Result<(), String> {
    persist_credential(&cred)?;
    persist_config(&config);
    persist_lockout(LockoutState::default());

    let now = timestamp::now_secs();
    let (final_config, final_state) = {
        let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
        guard.credential = Some(cred);
        guard.config = config;
        guard.state.clear_all_unlocks();
        guard.state.lockout = LockoutState::default();
        guard.state.initialized = true;
        guard.settings_auth_granted_at_secs = if unlock_app_session { Some(now) } else { None };
        if unlock_app_session && guard.config.is_scope_enabled(LockScope::App) {
            guard.mark_scope_unlocked(LockScope::App, now);
        }
        (guard.config.clone(), guard.state)
    };

    mirror_signals(final_config.clone(), final_state);
    sync_redaction(&final_config, &final_state, now);
    Ok(())
}

/// Hash and persist a new Privacy Lock PIN/passphrase along with `config`.
///
/// Leaves all enabled scopes locked (fail-closed) until unlocked.
pub fn configure_pin(secret: &str, config: PrivacyLockConfig) -> Result<(), String> {
    ensure_initialized_sync();
    let cred = platform_lock::hash_pin_or_passphrase(secret)?;
    commit_configured_credential(cred, config, false)
}

/// Async helper for Settings initial setup: hashes `secret` off the UI thread,
/// persists the credential and `config`, and keeps the current `App` session
/// unlocked so the user can finish adjusting scope toggles without being
/// interrupted immediately.
pub async fn configure_pin_for_active_session_async(
    secret: ZeroizeString,
    config: PrivacyLockConfig,
) -> Result<(), String> {
    ensure_initialized_sync();
    #[cfg(feature = "native")]
    let cred = tokio::task::spawn_blocking(move || {
        let res = platform_lock::hash_pin_or_passphrase(&secret);
        drop(secret);
        res
    })
    .await
    .map_err(|e| format!("Privacy Lock hashing task failed: {e}"))??;

    #[cfg(not(feature = "native"))]
    let cred = {
        crate::platform::timer::sleep_ms(10).await;
        let res = platform_lock::hash_pin_or_passphrase(&secret);
        drop(secret);
        res?
    };

    commit_configured_credential(cred, config, true)
}

/// Replace an existing PIN/passphrase after verifying `current_secret` (enforcing
/// exponential lockout). Preserves current config and active scope unlocks.
pub fn change_pin(current_secret: &str, new_secret: &str) -> Result<(), String> {
    ensure_initialized_sync();
    let now = timestamp::now_secs();
    let cred_snapshot = {
        let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
        let rem = guard.remaining_lockout_secs(now);
        if rem > 0 {
            return Err(format!("Too many failed attempts. Try again in {rem}s."));
        }
        guard
            .credential
            .clone()
            .ok_or_else(|| "Privacy Lock is not configured yet.".to_string())?
    };

    if new_secret.trim().is_empty() || new_secret.chars().count() < platform_lock::MIN_SECRET_LEN {
        return Err(format!(
            "New PIN or passphrase must be at least {} characters.",
            platform_lock::MIN_SECRET_LEN
        ));
    }

    let valid = platform_lock::verify_pin_or_passphrase(current_secret, &cred_snapshot);
    if !valid {
        let (err, config, state) = {
            let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
            let err = guard.record_failed_attempt(now);
            (err, guard.config.clone(), guard.state)
        };
        persist_lockout(state.lockout);
        mirror_signals(config, state);
        return Err(err);
    }

    let next_cred = platform_lock::hash_pin_or_passphrase(new_secret)?;
    commit_changed_credential(next_cred)
}

/// Async non-blocking variant of [`change_pin`] for Settings UI.
pub async fn change_pin_async(
    current_secret: ZeroizeString,
    new_secret: ZeroizeString,
) -> Result<(), String> {
    ensure_initialized_sync();
    let now = timestamp::now_secs();
    let cred_snapshot = {
        let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
        let rem = guard.remaining_lockout_secs(now);
        if rem > 0 {
            return Err(format!("Too many failed attempts. Try again in {rem}s."));
        }
        guard
            .credential
            .clone()
            .ok_or_else(|| "Privacy Lock is not configured yet.".to_string())?
    };

    if new_secret.trim().is_empty() || new_secret.chars().count() < platform_lock::MIN_SECRET_LEN {
        return Err(format!(
            "New PIN or passphrase must be at least {} characters.",
            platform_lock::MIN_SECRET_LEN
        ));
    }

    #[cfg(feature = "native")]
    let outcome = tokio::task::spawn_blocking(move || {
        let ok = platform_lock::verify_pin_or_passphrase(&current_secret, &cred_snapshot);
        drop(current_secret);
        if !ok {
            drop(new_secret);
            return Ok(None);
        }
        let next = platform_lock::hash_pin_or_passphrase(&new_secret);
        drop(new_secret);
        next.map(Some)
    })
    .await
    .map_err(|e| format!("Privacy Lock update task failed: {e}"))??;

    #[cfg(not(feature = "native"))]
    let outcome = {
        crate::platform::timer::sleep_ms(10).await;
        let ok = platform_lock::verify_pin_or_passphrase(&current_secret, &cred_snapshot);
        drop(current_secret);
        if !ok {
            drop(new_secret);
            None
        } else {
            let next = platform_lock::hash_pin_or_passphrase(&new_secret);
            drop(new_secret);
            Some(next?)
        }
    };

    let Some(next_cred) = outcome else {
        let fail_now = timestamp::now_secs();
        let (err, config, state) = {
            let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
            let err = guard.record_failed_attempt(fail_now);
            (err, guard.config.clone(), guard.state)
        };
        persist_lockout(state.lockout);
        mirror_signals(config, state);
        return Err(err);
    };

    commit_changed_credential(next_cred)
}

fn commit_changed_credential(next_cred: PrivacyLockCredential) -> Result<(), String> {
    persist_credential(&next_cred)?;
    persist_lockout(LockoutState::default());

    let (config, state) = {
        let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
        guard.credential = Some(next_cred);
        guard.state.lockout = LockoutState::default();
        (guard.config.clone(), guard.state)
    };
    mirror_signals(config, state);
    Ok(())
}

/// Returns `true` when a short-lived Privacy Lock settings authorization is
/// currently active (allowing weakening configuration changes).
pub fn is_settings_authorized() -> bool {
    ensure_initialized_sync();
    let now = timestamp::now_secs();
    let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
    guard.has_valid_settings_auth(now)
}

/// Immediately clear any active Privacy Lock settings authorization window.
pub fn revoke_settings_authorization() {
    let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
    guard.clear_settings_auth();
}

/// Verify `secret` against the stored credential (with exponential lockout
/// enforcement) and grant a short-lived ([`SETTINGS_AUTH_WINDOW_SECS`]) window
/// to apply weakening Privacy Lock configuration changes.
pub fn authorize_privacy_settings_with_pin(secret: &str) -> Result<(), String> {
    ensure_initialized_sync();
    let now = timestamp::now_secs();
    let (res, lockout_changed, config, state) = {
        let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
        let (res, lockout_changed) = guard.verify_and_authorize_settings_secret(secret, now);
        (res, lockout_changed, guard.config.clone(), guard.state)
    };
    if lockout_changed {
        persist_lockout(state.lockout);
    }
    mirror_signals(config, state);
    res
}

/// Async non-blocking variant of [`authorize_privacy_settings_with_pin`] for
/// Settings UI prompts.
pub async fn authorize_privacy_settings_with_pin_async(
    secret: ZeroizeString,
) -> Result<(), String> {
    ensure_initialized_sync();
    let now = timestamp::now_secs();
    let cred = {
        let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
        let rem = guard.remaining_lockout_secs(now);
        if rem > 0 {
            return Err(format!("Too many failed attempts. Try again in {rem}s."));
        }
        match guard.credential.clone() {
            Some(c) => c,
            None => {
                return Err("Privacy Lock credential is missing on this device.".to_string());
            }
        }
    };

    #[cfg(feature = "native")]
    let valid = tokio::task::spawn_blocking(move || {
        let ok = platform_lock::verify_pin_or_passphrase(&secret, &cred);
        drop(secret);
        ok
    })
    .await
    .map_err(|e| format!("Privacy Lock verification task failed: {e}"))?;

    #[cfg(not(feature = "native"))]
    let valid = {
        crate::platform::timer::sleep_ms(10).await;
        let ok = platform_lock::verify_pin_or_passphrase(&secret, &cred);
        drop(secret);
        ok
    };

    let finish_now = timestamp::now_secs();
    let (res, lockout_changed, config, state) = {
        let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
        let (res, lockout_changed) =
            guard.apply_settings_verification_outcome(valid, finish_now);
        (res, lockout_changed, guard.config.clone(), guard.state)
    };
    if lockout_changed {
        persist_lockout(state.lockout);
    }
    mirror_signals(config, state);
    res
}

/// Authenticate via device biometrics to grant a short-lived
/// ([`SETTINGS_AUTH_WINDOW_SECS`]) window for weakening Privacy Lock settings.
pub async fn authorize_privacy_settings_with_biometric_async() -> Result<(), String> {
    ensure_initialized_sync();
    {
        let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
        if !guard.config.enabled {
            return Ok(());
        }
        if !guard.config.use_biometrics {
            return Err("Biometric unlock is not enabled in Privacy Lock settings.".to_string());
        }
    }
    if !platform_lock::is_biometric_available() {
        return Err("Biometric authentication is not available on this device.".to_string());
    }
    let authed = platform_lock::authenticate_biometric_async(
        "Verify Privacy Lock".to_string(),
        "Authenticate to change Privacy Lock settings.".to_string(),
    )
    .await?;
    if !authed {
        return Err("Biometric authentication was cancelled or did not succeed.".to_string());
    }
    let now = timestamp::now_secs();
    let (had_lockout, config, state) = {
        let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
        let had_lockout = guard.state.lockout != LockoutState::default();
        guard.grant_settings_auth(now);
        (had_lockout, guard.config.clone(), guard.state)
    };
    if had_lockout {
        persist_lockout(state.lockout);
    }
    mirror_signals(config, state);
    Ok(())
}

/// Persist updated Privacy Lock scope/timeout/biometric toggles.
///
/// Refuses to activate `config.enabled = true` when no credential exists yet,
/// and rejects any weakening change (`config_change_weakens_protection`) unless
/// a recent settings authorization (`authorize_privacy_settings_with_pin*` /
/// `authorize_privacy_settings_with_biometric_async`) is active.
pub fn update_config(config: PrivacyLockConfig) -> Result<(), String> {
    ensure_initialized_sync();
    let now = timestamp::now_secs();
    let (applied_config, applied_state) = {
        let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
        guard.apply_config_update_checked(config, now)?;
        (guard.config.clone(), guard.state)
    };
    persist_config(&applied_config);
    mirror_signals(applied_config.clone(), applied_state);
    sync_redaction(&applied_config, &applied_state, now);
    Ok(())
}

/// Disable Privacy Lock and remove the stored PIN/passphrase credential.
///
/// When Privacy Lock is enabled with a configured credential, `current_secret`
/// MUST be supplied and verified (with exponential lockout enforcement).
pub fn disable_privacy_lock(current_secret: Option<&str>) -> Result<(), String> {
    ensure_initialized_sync();
    let now = timestamp::now_secs();
    let needs_verify = {
        let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
        if guard.config.enabled {
            let rem = guard.remaining_lockout_secs(now);
            if rem > 0 {
                return Err(format!("Too many failed attempts. Try again in {rem}s."));
            }
            guard.credential.clone()
        } else {
            None
        }
    };

    if let Some(cred) = needs_verify {
        let secret = current_secret.ok_or_else(|| {
            "Current PIN or passphrase is required to disable Privacy Lock.".to_string()
        })?;
        if !platform_lock::verify_pin_or_passphrase(secret, &cred) {
            let (err, config, state) = {
                let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
                let err = guard.record_failed_attempt(now);
                (err, guard.config.clone(), guard.state)
            };
            persist_lockout(state.lockout);
            mirror_signals(config, state);
            return Err(err);
        }
    }

    commit_disable_privacy_lock();
    Ok(())
}

/// Async non-blocking variant of [`disable_privacy_lock`] for Settings UI.
pub async fn disable_privacy_lock_async(
    current_secret: Option<ZeroizeString>,
) -> Result<(), String> {
    ensure_initialized_sync();
    let now = timestamp::now_secs();
    let needs_verify = {
        let guard = ENGINE.read().unwrap_or_else(|e| e.into_inner());
        if guard.config.enabled {
            let rem = guard.remaining_lockout_secs(now);
            if rem > 0 {
                return Err(format!("Too many failed attempts. Try again in {rem}s."));
            }
            guard.credential.clone()
        } else {
            None
        }
    };

    if let Some(cred) = needs_verify {
        let secret = current_secret.ok_or_else(|| {
            "Current PIN or passphrase is required to disable Privacy Lock.".to_string()
        })?;
        #[cfg(feature = "native")]
        let valid = tokio::task::spawn_blocking(move || {
            let ok = platform_lock::verify_pin_or_passphrase(&secret, &cred);
            drop(secret);
            ok
        })
        .await
        .map_err(|e| format!("Privacy Lock verification task failed: {e}"))?;

        #[cfg(not(feature = "native"))]
        let valid = {
            crate::platform::timer::sleep_ms(10).await;
            let ok = platform_lock::verify_pin_or_passphrase(&secret, &cred);
            drop(secret);
            ok
        };

        if !valid {
            let fail_now = timestamp::now_secs();
            let (err, config, state) = {
                let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
                let err = guard.record_failed_attempt(fail_now);
                (err, guard.config.clone(), guard.state)
            };
            persist_lockout(state.lockout);
            mirror_signals(config, state);
            return Err(err);
        }
    }

    commit_disable_privacy_lock();
    Ok(())
}

fn commit_disable_privacy_lock() {
    let (config, state) = {
        let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
        guard.config.enabled = false;
        guard.config.use_biometrics = false;
        guard.credential = None;
        guard.settings_auth_granted_at_secs = None;
        guard.state.clear_all_unlocks();
        guard.state.lockout = LockoutState::default();
        (guard.config.clone(), guard.state)
    };
    persist_config(&config);
    persist_lockout(LockoutState::default());
    delete_credential_from_storage();
    mirror_signals(config, state);
    platform_lock::sync_android_lock_redaction_flag(false);
}

#[cfg(test)]
pub(crate) static TEST_ENGINE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) struct TestEngineGuard {
    prev: PrivacyLockEngine,
}

#[cfg(test)]
impl Drop for TestEngineGuard {
    fn drop(&mut self) {
        let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
        *guard = self.prev.clone();
    }
}

#[cfg(test)]
pub(crate) fn install_test_engine(config: PrivacyLockConfig, pin: &str) -> TestEngineGuard {
    let cred = platform_lock::hash_pin_or_passphrase_with_iterations(pin, 100)
        .expect("hash test pin");
    let mut guard = ENGINE.write().unwrap_or_else(|e| e.into_inner());
    let prev = guard.clone();
    *guard = PrivacyLockEngine {
        config,
        state: PrivacyLockState {
            initialized: true,
            ..PrivacyLockState::default()
        },
        credential: Some(cred),
        settings_auth_granted_at_secs: None,
    };
    TestEngineGuard { prev }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_engine(config: PrivacyLockConfig, pin: &str) -> PrivacyLockEngine {
        let cred = platform_lock::hash_pin_or_passphrase_with_iterations(pin, 100)
            .expect("hash test pin");
        PrivacyLockEngine {
            config,
            state: PrivacyLockState {
                initialized: true,
                ..PrivacyLockState::default()
            },
            credential: Some(cred),
            settings_auth_granted_at_secs: None,
        }
    }

    #[test]
    fn cold_start_locks_only_enabled_scopes() {
        let cfg = PrivacyLockConfig {
            enabled: true,
            lock_app: true,
            lock_messages: true,
            lock_wallet: false,
            lock_key_backup: true,
            ..PrivacyLockConfig::default()
        };
        let engine = test_engine(cfg, "123456");

        assert!(engine.evaluate_scope_locked(LockScope::App, 1_000));
        assert!(engine.evaluate_scope_locked(LockScope::Messages, 1_000));
        assert!(!engine.evaluate_scope_locked(LockScope::Wallet, 1_000));
        assert!(engine.evaluate_scope_locked(LockScope::KeyBackup, 1_000));
        assert!(engine.should_redact_notifications(1_000));

        // Master switch off unlocks everything regardless of scope flags.
        let mut disabled_cfg = engine.config.clone();
        disabled_cfg.enabled = false;
        let disabled_engine = test_engine(disabled_cfg, "123456");
        for scope in LockScope::ALL {
            assert!(!disabled_engine.evaluate_scope_locked(scope, 1_000));
        }
        assert!(!disabled_engine.should_redact_notifications(1_000));
    }

    #[test]
    fn per_scope_isolation_keeps_other_scopes_locked() {
        let cfg = PrivacyLockConfig {
            enabled: true,
            lock_app: true,
            lock_messages: true,
            lock_wallet: true,
            lock_key_backup: true,
            inactivity_timeout_secs: 300,
            ..PrivacyLockConfig::default()
        };
        let mut engine = test_engine(cfg, "246810");

        // Unlock App only: Messages, Wallet, and KeyBackup remain locked.
        let (res, _) = engine.verify_and_unlock_secret(LockScope::App, "246810", 1_000);
        assert!(res.is_ok());
        assert!(!engine.evaluate_scope_locked(LockScope::App, 1_000));
        assert!(engine.evaluate_scope_locked(LockScope::Messages, 1_000));
        assert!(engine.evaluate_scope_locked(LockScope::Wallet, 1_000));
        assert!(engine.evaluate_scope_locked(LockScope::KeyBackup, 1_000));
        // Notifications remain redacted while Messages is still locked.
        assert!(engine.should_redact_notifications(1_000));

        // Unlock Messages: Wallet and KeyBackup still stay locked; notifications unredacted.
        let (res, _) = engine.verify_and_unlock_secret(LockScope::Messages, "246810", 1_010);
        assert!(res.is_ok());
        assert!(!engine.evaluate_scope_locked(LockScope::Messages, 1_010));
        assert!(engine.evaluate_scope_locked(LockScope::Wallet, 1_010));
        assert!(engine.evaluate_scope_locked(LockScope::KeyBackup, 1_010));
        assert!(!engine.should_redact_notifications(1_010));

        // Unlock Wallet: KeyBackup still locked.
        let (res, _) = engine.verify_and_unlock_secret(LockScope::Wallet, "246810", 1_020);
        assert!(res.is_ok());
        assert!(!engine.evaluate_scope_locked(LockScope::Wallet, 1_020));
        assert!(engine.evaluate_scope_locked(LockScope::KeyBackup, 1_020));
    }

    #[test]
    fn inactivity_timeout_expiration_and_activity_renewal() {
        let cfg = PrivacyLockConfig {
            enabled: true,
            lock_app: true,
            inactivity_timeout_secs: 60,
            lock_on_background: false,
            ..PrivacyLockConfig::default()
        };
        let mut engine = test_engine(cfg, "777777");

        let (res, _) = engine.verify_and_unlock_secret(LockScope::App, "777777", 1_000);
        assert!(res.is_ok());
        assert!(!engine.evaluate_scope_locked(LockScope::App, 1_059));

        // User activity within window extends lifetime.
        assert!(!engine.record_activity(1_050));
        assert!(!engine.evaluate_scope_locked(LockScope::App, 1_109));
        assert_eq!(engine.seconds_until_scope_expiry(LockScope::App, 1_100), 10);

        // Idle for >= 60s expires unlock.
        assert!(engine.evaluate_scope_locked(LockScope::App, 1_110));

        // Activity arriving AFTER expiry must lock, never revive the expired unlock.
        assert!(engine.record_activity(1_115));
        assert!(engine.evaluate_scope_locked(LockScope::App, 1_115));
        assert_eq!(engine.state.app_unlocked_at_secs, None);
    }

    #[test]
    fn immediate_background_timeout_and_clock_rollback_protection() {
        let cfg = PrivacyLockConfig {
            enabled: true,
            lock_app: true,
            inactivity_timeout_secs: 0,
            lock_on_background: false,
            ..PrivacyLockConfig::default()
        };
        let mut engine = test_engine(cfg, "909090");

        let (res, _) = engine.verify_and_unlock_secret(LockScope::App, "909090", 5_000);
        assert!(res.is_ok());
        // Foreground stays unlocked even after a long interval when timeout == 0.
        assert!(!engine.evaluate_scope_locked(LockScope::App, 9_000));
        // Clock rollback before unlock timestamp fails closed.
        assert!(engine.evaluate_scope_locked(LockScope::App, 4_999));

        // Backgrounding immediately locks when timeout == 0 ("immediate on background").
        assert!(engine.lock_on_background_if_enabled());
        assert!(engine.evaluate_scope_locked(LockScope::App, 9_001));
    }

    #[test]
    fn exponential_anti_brute_force_lockout_schedule() {
        assert_eq!(lockout_duration_secs(0), 0);
        assert_eq!(lockout_duration_secs(4), 0);
        assert_eq!(lockout_duration_secs(5), 30);
        assert_eq!(lockout_duration_secs(6), 60);
        assert_eq!(lockout_duration_secs(7), 120);
        assert_eq!(lockout_duration_secs(8), 300);
        assert_eq!(lockout_duration_secs(20), 300);

        let cfg = PrivacyLockConfig {
            enabled: true,
            lock_app: true,
            ..PrivacyLockConfig::default()
        };
        let mut engine = test_engine(cfg, "correct-pin");
        let mut now = 10_000u64;

        // Failures 1..=4: rejected with zero cooldown.
        for attempt in 1..=4 {
            let (res, changed) = engine.verify_and_unlock_secret(LockScope::App, "wrong", now);
            assert!(res.is_err());
            assert!(changed);
            assert_eq!(engine.state.lockout.failed_attempts, attempt);
            assert_eq!(engine.remaining_lockout_secs(now), 0);
        }

        // Failure 5 -> 30s lockout.
        let (res, changed) = engine.verify_and_unlock_secret(LockScope::App, "wrong", now);
        assert!(res.is_err());
        assert!(changed);
        assert_eq!(engine.state.lockout.failed_attempts, 5);
        assert_eq!(engine.remaining_lockout_secs(now), 30);

        // Even the CORRECT PIN is blocked while inside the 30s lockout window.
        let (blocked_res, changed) =
            engine.verify_and_unlock_secret(LockScope::App, "correct-pin", now + 15);
        assert!(blocked_res.is_err());
        assert!(!changed);
        assert!(engine.evaluate_scope_locked(LockScope::App, now + 15));

        // After 30s expires: failure 6 -> 60s lockout.
        now += 30;
        assert_eq!(engine.remaining_lockout_secs(now), 0);
        let (res, _) = engine.verify_and_unlock_secret(LockScope::App, "wrong", now);
        assert!(res.is_err());
        assert_eq!(engine.state.lockout.failed_attempts, 6);
        assert_eq!(engine.remaining_lockout_secs(now), 60);

        // After 60s expires: failure 7 -> 120s lockout.
        now += 60;
        let (res, _) = engine.verify_and_unlock_secret(LockScope::App, "wrong", now);
        assert!(res.is_err());
        assert_eq!(engine.state.lockout.failed_attempts, 7);
        assert_eq!(engine.remaining_lockout_secs(now), 120);

        // After 120s expires: failure 8 -> 300s lockout.
        now += 120;
        let (res, _) = engine.verify_and_unlock_secret(LockScope::App, "wrong", now);
        assert!(res.is_err());
        assert_eq!(engine.state.lockout.failed_attempts, 8);
        assert_eq!(engine.remaining_lockout_secs(now), 300);

        // After 300s expires: failure 9 -> capped at 300s lockout.
        now += 300;
        let (res, _) = engine.verify_and_unlock_secret(LockScope::App, "wrong", now);
        assert!(res.is_err());
        assert_eq!(engine.state.lockout.failed_attempts, 9);
        assert_eq!(engine.remaining_lockout_secs(now), 300);

        // After 300s expires: correct PIN unlocks and resets lockout counter completely.
        now += 300;
        let (res, changed) = engine.verify_and_unlock_secret(LockScope::App, "correct-pin", now);
        assert!(res.is_ok());
        assert!(changed);
        assert_eq!(engine.state.lockout, LockoutState::default());
        assert!(!engine.evaluate_scope_locked(LockScope::App, now));
    }

    #[test]
    fn config_update_relocks_newly_enabled_scopes_and_rejects_enable_without_credential() {
        let mut engine = PrivacyLockEngine::default();
        engine.apply_config_update(
            PrivacyLockConfig {
                enabled: true,
                lock_app: true,
                ..PrivacyLockConfig::default()
            },
            1_000,
        );
        assert!(
            !engine.config.enabled,
            "must never enable Privacy Lock without a configured credential"
        );

        let mut configured = test_engine(
            PrivacyLockConfig {
                enabled: true,
                lock_app: true,
                lock_wallet: false,
                ..PrivacyLockConfig::default()
            },
            "5555",
        );
        let (res, _) = configured.verify_and_unlock_secret(LockScope::App, "5555", 1_000);
        assert!(res.is_ok());
        assert!(!configured.evaluate_scope_locked(LockScope::App, 1_000));

        // Turning on Wallet keeps App unlocked while requiring fresh unlock for Wallet.
        let mut next_cfg = configured.config.clone();
        next_cfg.lock_wallet = true;
        configured.apply_config_update(next_cfg, 1_010);
        assert!(!configured.evaluate_scope_locked(LockScope::App, 1_010));
        assert!(configured.evaluate_scope_locked(LockScope::Wallet, 1_010));
    }

    #[test]
    fn config_change_weakens_protection_detects_all_weakening_transitions() {
        // When Privacy Lock is off, no transition weakens active protection.
        let off = PrivacyLockConfig {
            enabled: false,
            lock_app: true,
            ..PrivacyLockConfig::default()
        };
        let mut on = off.clone();
        on.enabled = true;
        assert!(!config_change_weakens_protection(&off, &on));
        assert!(!config_change_weakens_protection(&off, &PrivacyLockConfig::default()));

        let base = PrivacyLockConfig {
            enabled: true,
            use_biometrics: false,
            lock_app: true,
            lock_messages: true,
            lock_wallet: true,
            lock_key_backup: true,
            inactivity_timeout_secs: 300,
            lock_on_background: true,
        };

        // No-op does not weaken.
        assert!(!config_change_weakens_protection(&base, &base));

        // Disabling master switch weakens.
        let mut next = base.clone();
        next.enabled = false;
        assert!(config_change_weakens_protection(&base, &next));

        // Disabling any enabled scope weakens.
        for mutate in [
            |c: &mut PrivacyLockConfig| c.lock_app = false,
            |c: &mut PrivacyLockConfig| c.lock_messages = false,
            |c: &mut PrivacyLockConfig| c.lock_wallet = false,
            |c: &mut PrivacyLockConfig| c.lock_key_backup = false,
        ] {
            let mut next = base.clone();
            mutate(&mut next);
            assert!(config_change_weakens_protection(&base, &next));
        }

        // Enabling additional scopes does NOT weaken.
        let partial = PrivacyLockConfig {
            enabled: true,
            lock_app: true,
            lock_messages: false,
            lock_wallet: false,
            lock_key_backup: false,
            inactivity_timeout_secs: 300,
            lock_on_background: false,
            use_biometrics: false,
        };
        let mut strengthened = partial.clone();
        strengthened.lock_messages = true;
        strengthened.lock_wallet = true;
        strengthened.lock_key_backup = true;
        strengthened.lock_on_background = true;
        strengthened.inactivity_timeout_secs = 60;
        assert!(!config_change_weakens_protection(&partial, &strengthened));

        // Changing biometrics policy in either direction requires verification.
        let mut bio_on = base.clone();
        bio_on.use_biometrics = true;
        assert!(config_change_weakens_protection(&base, &bio_on));
        assert!(config_change_weakens_protection(&bio_on, &base));

        // Disabling lock_on_background weakens.
        let mut bg_off = base.clone();
        bg_off.lock_on_background = false;
        assert!(config_change_weakens_protection(&base, &bg_off));

        // Increasing inactivity timeout weakens.
        let mut longer = base.clone();
        longer.inactivity_timeout_secs = 900;
        assert!(config_change_weakens_protection(&base, &longer));

        // Moving from finite timeout to `0` (disabling foreground expiry) weakens.
        let mut immediate = base.clone();
        immediate.inactivity_timeout_secs = 0;
        assert!(config_change_weakens_protection(&base, &immediate));

        // Moving from `0` (immediate on background) to finite timeout also weakens.
        assert!(config_change_weakens_protection(&immediate, &base));

        // Tightening positive timeout (300 -> 60) strengthens and does NOT require re-auth.
        let mut tighter = base.clone();
        tighter.inactivity_timeout_secs = 60;
        assert!(!config_change_weakens_protection(&base, &tighter));
    }

    #[test]
    fn unauthorized_weakening_update_config_rejected_and_authorized_window_enforced() {
        let base = PrivacyLockConfig {
            enabled: true,
            use_biometrics: false,
            lock_app: true,
            lock_messages: true,
            lock_wallet: false,
            lock_key_backup: true,
            inactivity_timeout_secs: 300,
            lock_on_background: true,
        };
        let mut engine = test_engine(base.clone(), "secret-1234");

        // Strengthening without prior settings auth succeeds.
        let mut tighten = base.clone();
        tighten.lock_wallet = true;
        tighten.inactivity_timeout_secs = 60;
        assert!(engine.apply_config_update_checked(tighten.clone(), 1_000).is_ok());
        assert_eq!(engine.config, tighten);

        // Weakening without settings auth MUST fail and leave config untouched.
        let mut weaken_wallet = tighten.clone();
        weaken_wallet.lock_wallet = false;
        let err = engine
            .apply_config_update_checked(weaken_wallet.clone(), 1_005)
            .expect_err("unauthorized weakening must be rejected");
        assert!(err.contains("Authentication"), "unexpected error: {err}");
        assert_eq!(engine.config, tighten);

        // Wrong PIN fails and increments lockout without granting auth.
        let (bad_auth, changed) = engine.verify_and_authorize_settings_secret("wrong-pin", 1_006);
        assert!(bad_auth.is_err());
        assert!(changed);
        assert!(!engine.has_valid_settings_auth(1_006));
        assert!(engine.apply_config_update_checked(weaken_wallet.clone(), 1_006).is_err());

        // Correct PIN grants 60s authorization window.
        let (ok_auth, _) = engine.verify_and_authorize_settings_secret("secret-1234", 1_010);
        assert!(ok_auth.is_ok());
        assert!(engine.has_valid_settings_auth(1_010));
        assert!(engine.has_valid_settings_auth(1_010 + SETTINGS_AUTH_WINDOW_SECS - 1));
        assert!(!engine.has_valid_settings_auth(1_010 + SETTINGS_AUTH_WINDOW_SECS));
        // Clock rollback fails closed.
        assert!(!engine.has_valid_settings_auth(1_009));

        // Weakening succeeds while inside the 60s window.
        assert!(engine.apply_config_update_checked(weaken_wallet.clone(), 1_030).is_ok());
        assert_eq!(engine.config, weaken_wallet);

        // Once expired, further weakening is rejected again.
        let mut weaken_app = weaken_wallet.clone();
        weaken_app.lock_app = false;
        assert!(engine
            .apply_config_update_checked(weaken_app.clone(), 1_010 + SETTINGS_AUTH_WINDOW_SECS)
            .is_err());
        assert_eq!(engine.config, weaken_wallet);

        // Locking all scopes or background lock immediately revokes settings authorization.
        let (re_auth, _) = engine.verify_and_authorize_settings_secret("secret-1234", 2_000);
        assert!(re_auth.is_ok());
        assert!(engine.has_valid_settings_auth(2_000));
        engine.lock_all();
        assert!(!engine.has_valid_settings_auth(2_001));

        let (re_auth2, _) = engine.verify_and_authorize_settings_secret("secret-1234", 2_010);
        assert!(re_auth2.is_ok());
        assert!(engine.lock_on_background_if_enabled());
        assert!(!engine.has_valid_settings_auth(2_011));
    }

    #[test]
    fn public_update_config_rejects_unauthorized_weakening_without_mutating_state() {
        let _lock = TEST_ENGINE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = PrivacyLockConfig {
            enabled: true,
            lock_app: true,
            lock_messages: true,
            lock_wallet: true,
            lock_key_backup: true,
            inactivity_timeout_secs: 300,
            lock_on_background: true,
            use_biometrics: false,
        };
        let _guard = install_test_engine(base.clone(), "86420");

        let mut weakened = base.clone();
        weakened.lock_wallet = false;
        assert!(
            update_config(weakened).is_err(),
            "public update_config must reject unauthorized weakening"
        );
        assert_eq!(snapshot_config_and_state().0, base);
        assert!(!is_settings_authorized());
    }
}
