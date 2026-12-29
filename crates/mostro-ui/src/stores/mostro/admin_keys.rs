//! Mostro admin/solver key management.
//!
//! Admin keys are used by solvers to take disputes, query live order state
//! (`Action::AdminOrderInfo`), settle/cancel trades, and chat with both
//! parties. They are distinct from `MostroKeys`:
//!
//! - Admin keys sign both layers (`identity == sender`).
//! - Admin keys do not rotate per trade.
//! - Secret key material is never logged and input buffers are zeroized.

use dioxus::prelude::*;
use nostr::key::Keys;
use zeroize::Zeroize;

const ADMIN_NSEC_KEY: &str = "mostro_admin_nsec";

fn scoped_admin_key_for(account_pubkey: Option<&str>) -> String {
    let resolved = account_pubkey
        .map(|pk| pk.trim().to_ascii_lowercase())
        .filter(|pk| !pk.is_empty())
        .or_else(|| {
            crate::stores::auth_store::get_pubkey()
                .map(|pk| pk.trim().to_ascii_lowercase())
                .filter(|pk| !pk.is_empty())
        });
    match resolved {
        Some(pk) => format!("{ADMIN_NSEC_KEY}_{pk}"),
        None => ADMIN_NSEC_KEY.to_string(),
    }
}

fn scoped_admin_key() -> String {
    scoped_admin_key_for(None)
}

/// Admin/solver key material.
#[derive(Clone, Debug)]
pub struct AdminKeys {
    pub keys: Keys,
}

/// Global reactive state. `None` when no admin keys are loaded.
pub static ADMIN_KEYS: GlobalSignal<Option<AdminKeys>> = Signal::global(|| None);

pub fn try_get() -> Option<AdminKeys> {
    dioxus::core::Runtime::try_current()?;
    ADMIN_KEYS.read().clone()
}

/// Non-tracking peek accessor for async/background stores (`L4`).
pub fn try_peek() -> Option<AdminKeys> {
    dioxus::core::Runtime::try_current()?;
    ADMIN_KEYS.peek().clone()
}

/// Load a persisted admin/solver key for the active account, if present.
pub fn init() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    if ADMIN_KEYS.peek().is_some() {
        return;
    }
    let key_name = scoped_admin_key();
    if let Some(mut raw) = crate::platform::secure_storage::get_or_migrate(&key_name) {
        if let Ok(keys) = Keys::parse(raw.trim()) {
            *ADMIN_KEYS.write() = Some(AdminKeys { keys });
        }
        raw.zeroize();
    }
}

/// Import and activate an admin/solver key (`nsec1...` or 64-char hex).
///
/// When `persist` is true, stores the key in per-account secure storage;
/// when false, keeps it in memory for the current session only.
/// Never echoes the raw key in error messages or logs.
pub fn set_from_secret(raw_secret: &str, persist: bool) -> Result<String, String> {
    let mut trimmed = raw_secret.trim().to_string();
    if trimmed.is_empty() {
        return Err("Enter a solver nsec or 64-character hex private key.".to_string());
    }
    let parsed = Keys::parse(&trimmed).map_err(|_| {
        trimmed.zeroize();
        "Invalid private key format (expected nsec1... or 64-char hex).".to_string()
    })?;
    let pubkey_hex = parsed.public_key().to_hex();

    if persist {
        let key_name = scoped_admin_key();
        if let Err(e) = crate::platform::secure_storage::set_secret(&key_name, &trimmed) {
            trimmed.zeroize();
            return Err(format!("Could not persist solver key in secure storage: {e}"));
        }
    }
    trimmed.zeroize();

    if dioxus::core::Runtime::try_current().is_some() {
        *ADMIN_KEYS.write() = Some(AdminKeys { keys: parsed });
    }
    Ok(pubkey_hex)
}

/// Clear admin keys from memory only (used on Web Vault lock).
pub fn clear_memory() {
    if dioxus::core::Runtime::try_current().is_some() {
        *ADMIN_KEYS.write() = None;
    }
}

/// Clear admin keys for a specific account from storage and memory.
///
/// Accepts `account_pubkey` explicitly because logout calls this after
/// `clear_auth()` has nulled `auth_store::get_pubkey()`.
pub fn clear_for_account(account_pubkey: Option<&str>) {
    let scoped = scoped_admin_key_for(account_pubkey);
    let _ = crate::platform::secure_storage::delete_secret(&scoped);
    let _ = crate::platform::storage::delete(&scoped);
    let _ = crate::platform::secure_storage::delete_secret(ADMIN_NSEC_KEY);
    let _ = crate::platform::storage::delete(ADMIN_NSEC_KEY);
    clear_memory();
}

/// Clear admin keys for the active account from storage and memory.
pub fn clear() {
    clear_for_account(None);
}
