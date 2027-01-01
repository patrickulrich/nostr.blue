use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use nostr::key::{Keys, PublicKey};
use nostr::nips::nip19::ToBech32;
use serde::{Deserialize, Serialize};

mod login;
mod nip46;
mod session;
mod warmup;

pub use login::*;
pub use nip46::*;
pub use session::*;
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use session::supersede_session_for_tests;
use warmup::*;

pub(super) const STORAGE_KEY_AUTO_PASSWORD: &str = "nostr_auto_password";
pub(super) const STORAGE_KEY_GOOGLE_BACKUP_USER: &str = "google_backup_user";

/// Authentication state
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct AuthState {
    pub pubkey: Option<String>,
    pub is_authenticated: bool,
    pub login_method: Option<LoginMethod>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LoginMethod {
    BrowserExtension,
    PrivateKey,
    ReadOnly,
    RemoteSigner,
    #[cfg(feature = "mobile_platform")]
    AndroidSigner,
}

impl LoginMethod {
    /// Whether this login method signs through a signer that has to be
    /// asked and can refuse — an extension prompt, a remote signer, the
    /// Android app — or with a key held in memory. Read-only login has no
    /// signer to wait for.
    pub fn requires_signer(&self) -> bool {
        match self {
            Self::BrowserExtension | Self::PrivateKey | Self::RemoteSigner => true,
            #[cfg(feature = "mobile_platform")]
            Self::AndroidSigner => true,
            _ => false,
        }
    }
}
/// Global authentication state
pub static AUTH_STATE: GlobalSignal<AuthState> = Signal::global(AuthState::default);

/// Non-Dioxus mirror of `AUTH_STATE.pubkey`.
///
/// Some subsystems run outside the Dioxus runtime — most notably the
/// nostr-sdk admission policy, whose `admit_event` executes on raw tokio
/// worker threads where `GlobalSignal` reads panic (`Runtime::current()`
/// is thread-local). This plain `RwLock` mirror is readable from any
/// thread and kept in sync by [`write_auth_state`] at every auth state
/// transition.
static PUBKEY_MIRROR: std::sync::OnceLock<std::sync::RwLock<Option<String>>> =
    std::sync::OnceLock::new();

pub(super) fn pubkey_mirror() -> &'static std::sync::RwLock<Option<String>> {
    PUBKEY_MIRROR.get_or_init(|| std::sync::RwLock::new(None))
}

/// Write `AUTH_STATE` and sync the thread-safe pubkey mirror WITHOUT recording
/// into `account_roster` (used during cold-boot synchronous `init_auth()` before
/// `init_web_vault()` completes so encrypted credentials are never written to
/// plaintext `localStorage` before the WebCrypto vault opens — `D4`).
pub(super) fn write_auth_state_without_roster(state: AuthState) {
    *pubkey_mirror().write().expect("pubkey mirror poisoned") = state.pubkey.clone();
    *AUTH_STATE.write() = state;
}

/// Write `AUTH_STATE` and sync the thread-safe pubkey mirror.
/// Use this instead of `*AUTH_STATE.write() = ...` so the mirror can never
/// drift (a drifted mirror would admit the wrong user's NIP-70 events).
pub(super) fn write_auth_state(state: AuthState) {
    *pubkey_mirror().write().expect("pubkey mirror poisoned") = state.pubkey.clone();
    #[cfg(not(test))]
    if let (Some(pk), Some(method)) = (&state.pubkey, &state.login_method) {
        use crate::stores::account_roster::{self, RosterLoginMethod};
        let roster_method = match method {
            LoginMethod::PrivateKey => RosterLoginMethod::PrivateKey,
            LoginMethod::BrowserExtension => RosterLoginMethod::BrowserExtension,
            LoginMethod::RemoteSigner => RosterLoginMethod::RemoteSigner,
            LoginMethod::ReadOnly => RosterLoginMethod::ReadOnly,
            #[cfg(feature = "mobile_platform")]
            LoginMethod::AndroidSigner => RosterLoginMethod::AndroidSigner,
        };
        let profile_meta = crate::stores::profiles::get_profile(pk);
        let display_name = profile_meta
            .as_ref()
            .and_then(crate::stores::profiles::display_name_or_name);
        let picture = profile_meta
            .as_ref()
            .and_then(|m| m.picture.as_ref().filter(|s| !s.trim().is_empty()).cloned());
        let nip05 = profile_meta
            .as_ref()
            .and_then(|m| m.nip05.as_ref().filter(|s| !s.trim().is_empty()).cloned());
        let bunker_uri = (roster_method == RosterLoginMethod::RemoteSigner)
            .then(|| crate::platform::storage::get_string(STORAGE_KEY_BUNKER_URI))
            .flatten();
        let signer_package = (roster_method == RosterLoginMethod::AndroidSigner)
            .then(|| crate::platform::storage::get_string(STORAGE_KEY_SIGNER_PACKAGE))
            .flatten();
        account_roster::record_active_account(
            pk,
            roster_method,
            display_name,
            picture,
            nip05,
            bunker_uri,
            signer_package,
        );
    }
    *AUTH_STATE.write() = state;
}

/// Read the current pubkey from any thread, Dioxus runtime not required.
/// Mirrors `get_pubkey()` (which is runtime-bound).
///
/// Thread-safe reader for code running on SDK relay or native DB threads
/// outside a Dioxus runtime (e.g. `PolicyNdbDatabase`).
#[cfg_attr(not(any(feature = "native", test)), allow(dead_code))]
pub fn mirrored_pubkey() -> Option<String> {
    pubkey_mirror()
        .read()
        .expect("pubkey mirror poisoned")
        .clone()
}

/// Global keys (if using private key login)
pub(super) static KEYS: GlobalSignal<Option<Keys>> = Signal::global(|| None);
pub(super) const STORAGE_KEY_NSEC: &str = "nostr_nsec";
pub(super) const STORAGE_KEY_NCRYPTSEC: &str = "nostr_ncryptsec";
pub(super) const STORAGE_KEY_NPUB: &str = "nostr_npub";
pub(super) const STORAGE_KEY_METHOD: &str = "nostr_login_method";
pub(super) const STORAGE_KEY_BUNKER_URI: &str = "nostr_bunker_uri";
pub(super) const STORAGE_KEY_APP_KEYS: &str = "nostr_app_keys";
pub(super) const STORAGE_KEY_SIGNER_PACKAGE: &str = "signer_package";
/// State for password prompt modal (NIP-49 decryption)
#[derive(Clone, Debug, Default)]
pub struct PasswordPromptState {
    /// Whether the password modal should be shown
    pub required: bool,
    /// The encrypted key to decrypt (None = migration from plaintext nsec)
    pub ncryptsec: Option<String>,
    /// Optional expected hex pubkey when switching to a specific roster account.
    pub expected_pubkey: Option<String>,
    /// Optional account display label to announce via `UserNotice::AccountSwitched`
    /// only after unlock completes (`D11`).
    pub pending_switch_label: Option<String>,
    /// True when this prompt was opened to switch from an already-signed-in
    /// account to another roster account (so canceling must leave the current
    /// session intact rather than calling `teardown_cancelled_session`).
    pub is_account_switch: bool,
    /// Error message from last attempt
    pub error: Option<String>,
    /// Whether decryption is in progress
    pub loading: bool,
}
/// Global password prompt state
pub static PASSWORD_PROMPT: GlobalSignal<PasswordPromptState> =
    Signal::global(PasswordPromptState::default);

#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
pub static GOOGLE_BACKUP_STATE: GlobalSignal<
    crate::services::cloud_backup::GoogleBackupState,
> = Signal::global(crate::services::cloud_backup::GoogleBackupState::default);

/// Generate new keypair
pub fn generate_keys() -> Keys {
    let keys = Keys::generate();
    log::info!("Generated new keypair: {}", keys.public_key());
    keys
}
/// Get current keys (if logged in with private key)
pub fn get_keys() -> Option<Keys> {
    KEYS.read().clone()
}
/// Get current public key (hex format)
pub fn get_pubkey() -> Option<String> {
    let p = AUTH_STATE.read().pubkey.clone();
    if let Some(ref s) = p {
        debug_assert!(
            !s.starts_with("npub"),
            "get_pubkey returned bech32 instead of hex"
        );
    }
    p
}
/// Check if user is authenticated (can sign events)
pub fn is_authenticated() -> bool {
    AUTH_STATE.read().is_authenticated
}
/// Synchronous storage probe indicating whether a previous login method is
/// persisted on disk/localStorage and still being restored on cold boot.
pub fn has_stored_session_hint() -> bool {
    crate::platform::storage::get::<String>(STORAGE_KEY_METHOD)
        .ok()
        .is_some_and(|m| !m.trim().is_empty())
}
/// Get login method
pub fn get_login_method() -> Option<LoginMethod> {
    AUTH_STATE.read().login_method.clone()
}
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
pub fn is_google_backup_user() -> bool {
    crate::platform::storage::get::<String>(STORAGE_KEY_GOOGLE_BACKUP_USER).is_ok()
}

/// Export private key as nsec
pub fn export_nsec() -> Result<String, String> {
    let keys = get_keys().ok_or("Not logged in with private key")?;
    let Ok(nsec) = keys.secret_key().to_bech32();
    Ok(nsec)
}
/// Export public key as npub
pub fn export_npub() -> Result<String, String> {
    let pubkey_hex = get_pubkey().ok_or("Not logged in")?;
    let pubkey = PublicKey::parse(&pubkey_hex).map_err(|e| e.to_string())?;
    let Ok(npub) = pubkey.to_bech32();
    Ok(npub)
}
