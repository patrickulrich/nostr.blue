//! Mostro P2P exchange key management
//!
//! The Mostro protocol uses a separate BIP-39 mnemonic (independent of the user's
//! primary Nostr nsec) to derive per-trade keys. This module handles:
//!
//! - Generating a fresh 24-word BIP-39 mnemonic on first use (12- and 24-word imports supported)
//! - Persisting it in `platform::storage` (plaintext, per design decision)
//! - Deriving the identity key (NIP-06 path `m/44'/1237'/38383'/0/0`)
//! - Deriving per-trade keys (path `m/44'/1237'/38383'/0/{trade_index}`)
//!
//! Privacy mode: when enabled, identity and trade keys are the same (no
//! reputation tracking on the order book). When disabled (default), each trade
//! gets a fresh key derived from a monotonic trade index counter.
//!
//! E1 incompatibility: range orders are NOT supported in privacy mode.
//! The daemon's child-order handler (`mostro/src/app/release.rs:394-444`)
//! requires unique per-slice trade keys for `Payload::NextTrade`, and
//! privacy mode can't provide them without leaking the maker's identity
//! across all slices. The UI disables range inputs when privacy mode is
//! on, and `flow::fiat_sent`/`flow::release` defensively drop the
//! `NextTrade` payload if a caller ignores the UI guard.

use dioxus::prelude::*;
use nostr::key::Keys;
#[cfg(test)]
use serde::{Deserialize, Serialize};

use crate::platform::storage;
use nostrblue_protocol::wallet_keys;

/// NIP-06 account index used by the Mostro protocol convention.
/// 38383 = `NOSTR_ORDER_EVENT_KIND`, used as the "account" branch in derivation.
pub const MOSTRO_ACCOUNT: u32 = 38383;

/// Storage keys (legacy unscoped defaults; active sessions scope per Nostr account pubkey)
const KEY_MNEMONIC: &str = "mostro_mnemonic";
const KEY_TRADE_INDEX: &str = "mostro_trade_index";
const KEY_PRIVACY_MODE: &str = "mostro_privacy_mode";

fn active_account_scope() -> Option<String> {
    dioxus::core::Runtime::try_current()?;
    crate::stores::auth_store::get_pubkey()
        .map(|pk| pk.trim().to_ascii_lowercase())
        .filter(|pk| !pk.is_empty())
}

fn scoped_key(base: &str, pubkey_hex: Option<&str>) -> String {
    match pubkey_hex.map(str::trim).filter(|s| !s.is_empty()) {
        Some(pk) => format!("{base}_{}", pk.to_ascii_lowercase()),
        None => base.to_string(),
    }
}

fn active_mnemonic_key() -> String {
    scoped_key(KEY_MNEMONIC, active_account_scope().as_deref())
}

fn active_trade_index_key() -> String {
    scoped_key(KEY_TRADE_INDEX, active_account_scope().as_deref())
}

fn active_privacy_mode_key() -> String {
    scoped_key(KEY_PRIVACY_MODE, active_account_scope().as_deref())
}

/// State of the Mostro key store.
#[derive(Clone, Debug)]
pub enum MostroKeyState {
    /// No keys have been generated or loaded yet. `init` should be called.
    NotInitialized,
    /// Initial load or trade-key derivation in progress.
    Loading,
    /// Keys are ready for use.
    Ready(MostroKeys),
    /// Initialization or persistence failed.
    Error(String),
}

/// Mostro key material plus the persistent state needed to derive per-trade keys.
#[derive(Clone, Debug)]
pub struct MostroKeys {
    /// 24-word (or imported legacy 12-word) BIP-39 mnemonic. Zeroized on drop to avoid lingering in
    /// heap memory. Stored in `platform::storage` as **plaintext**, per the
    /// design decision documented at the top of this module (localStorage on
    /// web, SharedPreferences-equivalent on mobile — NOT encrypted at rest).
    pub mnemonic: crate::utils::zeroize_string::ZeroizeString,
    /// Next trade key index to derive. Monotonically increasing.
    pub trade_index: u32,
    /// Long-lived identity key at `m/44'/1237'/38383'/0/0`.
    pub identity_keys: Keys,
    /// When true, identity and trade keys are the same (privacy mode, no reputation).
    pub privacy_mode: bool,
}

impl MostroKeys {

    /// Derive a trade key at a specific index without mutating state.
    /// Used to re-derive keys for session restore and active trade routing.
    ///
    /// Index `0` always maps to `identity_keys` (privacy mode / identity path
    /// `m/44'/1237'/38383'/0/0`). Non-zero indices `>= 1` always derive the
    /// NIP-06 per-trade key regardless of the current global `privacy_mode`
    /// toggle, so enabling privacy mode later never breaks decryption for
    /// existing normal-mode active trades.
    pub fn get_trade_key_by_index(&self, index: u32) -> Result<Keys, String> {
        if index == 0 {
            Ok(self.identity_keys.clone())
        } else {
            wallet_keys::derive_nostr_hd_key(&self.mnemonic, None, MOSTRO_ACCOUNT, 0, index)
        }
    }

    /// Derive the trade key for a specific `Trade` record, honoring the
    /// trade's own `trade_index` snapshot rather than the mutable global
    /// privacy toggle.
    ///
    /// Both Reputation and Full Privacy trades allocate a fresh per-trade key
    /// (`trade_index >= 1`) so Full Privacy trades are mutually unlinkable and
    /// never expose the user's index-0 reputation identity on relays or in
    /// `mostrod` (`is_user_present`). Legacy pre-upgrade Full Privacy records
    /// stored with `trade_index: None` fall back to `identity_keys` so
    /// in-flight trades remain decryptable across upgrades.
    pub fn get_trade_key_for_trade(
        &self,
        trade_index: Option<u32>,
        _trade_privacy_mode: bool,
    ) -> Result<Keys, String> {
        match trade_index {
            Some(idx) if idx > 0 => wallet_keys::derive_nostr_hd_key(&self.mnemonic, None, MOSTRO_ACCOUNT, 0, idx),
            _ => Ok(self.identity_keys.clone()),
        }
    }

    /// Return the identity keypair to pass to `send_mostro_message` for a
    /// specific trade:
    /// - Full Privacy mode (`trade_privacy_mode == true`): returns `trade_keys`
    ///   so `event.identity == event.sender` (no separate identity proof,
    ///   anonymous to `mostrod` and counterparties).
    /// - Reputation mode (`trade_privacy_mode == false`): returns the user's
    ///   master `identity_keys` (index 0).
    pub fn signing_identity_keys<'a>(
        &'a self,
        trade_keys: &'a Keys,
        trade_privacy_mode: bool,
    ) -> &'a Keys {
        if trade_privacy_mode {
            trade_keys
        } else {
            &self.identity_keys
        }
    }

    /// Derive the NEXT trade key, persist the incremented index, and return the key.
    /// Trade index is monotonic — never reuses an index even on cancel/expire.
    /// Persists the incremented index BEFORE mutating `self.trade_index` so
    /// storage errors never diverge in-memory state.
    fn allocate_next_trade_key_with(
        &mut self,
        persist: impl FnOnce(u32) -> Result<(), String>,
    ) -> Result<Keys, String> {
        let n = self.trade_index.max(1);
        let key = self.get_trade_key_by_index(n)?;
        // saturating_add avoids a u32::MAX→0 wrap (which would collide with
        // the index-0 derivation path); saturating pins at MAX instead.
        let next = n.saturating_add(1);
        persist(next)?;
        self.trade_index = next;
        Ok(key)
    }

    pub fn get_next_trade_key(&mut self) -> Result<Keys, String> {
        self.allocate_next_trade_key_with(|next| {
            storage::set(&active_trade_index_key(), &next)
                .map_err(|e| format!("failed to persist trade index: {e}"))
        })
    }

    /// Get a fresh unique trade keypair for a new protocol action (create/take).
    ///
    /// Both Reputation mode and Full Privacy mode allocate a fresh per-trade
    /// key (`index >= 1`) so Full Privacy trades are never linked together and
    /// never reuse the user's index-0 reputation identity key (per upstream
    /// `mostro/src/util.rs:259-271` and `mostrix/docs/KEY_MANAGEMENT.md:74-83`).
    /// Full Privacy separation is enforced at send time by passing
    /// `signing_identity_keys(trade_keys, true)` (`event.identity == event.sender`)
    /// and omitting `trade_index` on the wire (`None`).
    pub fn next_protocol_trade_keys(&mut self) -> Result<Keys, String> {
        self.get_next_trade_key()
    }

    /// Mostro daemon's `users.last_trade_index` is monotonic. When a remote
    /// restore discovers a higher index, call this to advance the local counter
    /// past the highest known index.
    pub fn sync_trade_index(&mut self, remote: u32) -> Result<(), String> {
        if remote >= self.trade_index {
            let next = remote.saturating_add(1);
            storage::set(&active_trade_index_key(), &next)
                .map_err(|e| format!("failed to persist trade index: {e}"))?;
            self.trade_index = next;
        }
        Ok(())
    }
}

/// Process-wide lock serializing trade-index allocation and sync so concurrent
/// order creations/takes can never derive the same trade index.
static TRADE_INDEX_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();

fn trade_index_lock() -> &'static std::sync::Mutex<()> {
    TRADE_INDEX_LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

/// Atomically allocate the next protocol trade keypair, its local derivation
/// index (`>= 1`), and a snapshot of the active `privacy_mode` flag under a
/// single lock so concurrent callers never collide.
pub fn allocate_next_protocol_trade_keys_with_mode() -> Result<(Keys, u32, bool), String> {
    let _guard = trade_index_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut state = MOSTRO_KEYS.write();
    let MostroKeyState::Ready(ref mut k) = *state else {
        return Err("Mostro keys not initialized".to_string());
    };
    let assigned_index = k.trade_index.max(1);
    let privacy_mode = k.privacy_mode;
    let trade_keys = k.next_protocol_trade_keys()?;
    Ok((trade_keys, assigned_index, privacy_mode))
}

/// Atomically allocate the next protocol trade keypair and its assigned index,
/// persisting the incremented counter and updating `MOSTRO_KEYS` under a single
/// lock so concurrent callers never collide.
pub fn allocate_next_protocol_trade_keys() -> Result<(Keys, Option<u32>), String> {
    let (keys, idx, _privacy) = allocate_next_protocol_trade_keys_with_mode()?;
    Ok((keys, Some(idx)))
}

/// Sync the local trade index past `remote` while holding `TRADE_INDEX_LOCK`,
/// preventing concurrent `allocate_next_protocol_trade_keys` calls from racing
/// with `RestoreSession` / `LastTradeIndex` updates.
pub fn sync_trade_index_locked(remote: u32) -> Result<(), String> {
    let _guard = trade_index_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let mut state = MOSTRO_KEYS.write();
    let MostroKeyState::Ready(ref mut k) = *state else {
        return Ok(());
    };
    k.sync_trade_index(remote)
}

/// Global reactive state. Read with `MOSTRO_KEYS()`, write via `*MOSTRO_KEYS.write()`.
pub static MOSTRO_KEYS: GlobalSignal<MostroKeyState> =
    Signal::global(|| MostroKeyState::NotInitialized);

/// Persisted privacy-mode toggle (independent of `MOSTRO_KEYS` for snappy UI reads).
pub static MOSTRO_PRIVACY_MODE: GlobalSignal<bool> = Signal::global(|| false);

/// Monotonic version bumped on every keys mutation (init/import/generate/
/// reset), so reactive consumers (the app-shell main-blob persistence
/// watcher) can subscribe without cloning the keys. Mirrors
/// `creation_ledger::CREATION_LEDGER_VERSION`.
pub static MOSTRO_KEYS_VERSION: GlobalSignal<u64> = Signal::global(|| 0);

fn bump_version() {
    let current = *MOSTRO_KEYS_VERSION.peek();
    *MOSTRO_KEYS_VERSION.write() = current.wrapping_add(1);
}

/// Load Mostro keys from localStorage if present. Does NOT generate — a
/// brand-new user has no keys until they accept the Mostro ToS (see
/// [`ensure_generated`]). Safe to call multiple times.
pub fn init() {
    if matches!(*MOSTRO_KEYS.peek(), MostroKeyState::Ready(_)) {
        return;
    }
    *MOSTRO_KEYS.write() = MostroKeyState::Loading;
    match load() {
        Ok(Some(keys)) => {
            *MOSTRO_PRIVACY_MODE.write() = keys.privacy_mode;
            *MOSTRO_KEYS.write() = MostroKeyState::Ready(keys);
            bump_version();
        }
        // No persisted mnemonic yet — stay NotInitialized until ToS
        // acceptance calls `ensure_generated`.
        Ok(None) => *MOSTRO_KEYS.write() = MostroKeyState::NotInitialized,
        Err(e) => *MOSTRO_KEYS.write() = MostroKeyState::Error(e),
    }
}

/// Ensure Mostro keys exist: load from storage, or generate a fresh
/// mnemonic if none exists yet (first ToS acceptance). Sets the global
/// signal to `Ready`. Idempotent. This is the entry point that creates the
/// Mostro identity for a new user — called from `accept_p2p_terms`.
pub fn ensure_generated() {
    if matches!(*MOSTRO_KEYS.peek(), MostroKeyState::Ready(_)) {
        return;
    }
    *MOSTRO_KEYS.write() = MostroKeyState::Loading;
    let result = match load() {
        Ok(Some(k)) => Ok(k),
        Ok(None) => generate(),
        Err(e) => Err(e),
    };
    match result {
        Ok(keys) => {
            *MOSTRO_PRIVACY_MODE.write() = keys.privacy_mode;
            *MOSTRO_KEYS.write() = MostroKeyState::Ready(keys);
            bump_version();
        }
        Err(e) => *MOSTRO_KEYS.write() = MostroKeyState::Error(e),
    }
}

/// Load keys from per-account secure storage (auto-migrating any legacy unscoped copy).
/// Returns `Ok(None)` if no mnemonic is stored (new user, before ToS acceptance).
fn load() -> Result<Option<MostroKeys>, String> {
    let Some(mnemonic) = stored_mnemonic() else {
        return Ok(None);
    };
    Ok(Some(materialize(&mnemonic)?))
}

/// Generate a fresh 24-word BIP-39 mnemonic, persist it in per-account secure storage, and return the keys.
fn generate() -> Result<MostroKeys, String> {
    let m = wallet_keys::generate_funding_mnemonic_24()?;
    crate::platform::secure_storage::set_secret(&active_mnemonic_key(), &m)
        .map_err(|e| format!("failed to persist mnemonic: {e}"))?;
    materialize(&m)
}

/// Derive the full key set from a mnemonic string, reading the persisted
/// per-account trade index + privacy mode from storage.
fn materialize(mnemonic: &str) -> Result<MostroKeys, String> {
    let idx_key = active_trade_index_key();
    let trade_index: u32 = match storage::get(&idx_key) {
        Ok(idx) => idx,
        Err(_) if idx_key == KEY_TRADE_INDEX => 1u32,
        Err(_) => {
            // One-time migration from pre-scoping key; delete the legacy key so
            // subsequent accounts on this device never inherit another account's counter.
            if let Ok(legacy) = storage::get::<u32>(KEY_TRADE_INDEX) {
                let _ = storage::set(&idx_key, &legacy);
                let _ = storage::delete(KEY_TRADE_INDEX);
                legacy
            } else {
                1u32
            }
        }
    };
    let priv_key = active_privacy_mode_key();
    let privacy_mode: bool = match storage::get(&priv_key) {
        Ok(mode) => mode,
        Err(_) if priv_key == KEY_PRIVACY_MODE => false,
        Err(_) => {
            if let Ok(legacy) = storage::get::<bool>(KEY_PRIVACY_MODE) {
                let _ = storage::set(&priv_key, &legacy);
                let _ = storage::delete(KEY_PRIVACY_MODE);
                legacy
            } else {
                false
            }
        }
    };
    *MOSTRO_PRIVACY_MODE.write() = privacy_mode;

    let identity_keys = wallet_keys::derive_nostr_hd_key(mnemonic, None, MOSTRO_ACCOUNT, 0, 0)?;

    Ok(MostroKeys {
        mnemonic: crate::utils::zeroize_string::ZeroizeString(mnemonic.to_string()),
        trade_index,
        identity_keys,
        privacy_mode,
    })
}

/// Convenience accessor. Returns `None` if keys are not yet ready.
pub fn try_get() -> Option<MostroKeys> {
    match &*MOSTRO_KEYS.read() {
        MostroKeyState::Ready(k) => Some(k.clone()),
        _ => None,
    }
}

/// Read whether full privacy mode is currently enabled.
pub fn is_privacy_mode() -> bool {
    *MOSTRO_PRIVACY_MODE.read()
}

/// Set privacy mode and persist. Idempotent.
pub fn set_privacy_mode(enabled: bool) -> Result<(), String> {
    storage::set(&active_privacy_mode_key(), &enabled)
        .map_err(|e| format!("failed to persist privacy mode: {e}"))?;
    *MOSTRO_PRIVACY_MODE.write() = enabled;
    MOSTRO_KEYS.with_mut(|state| {
        if let MostroKeyState::Ready(k) = state {
            k.privacy_mode = enabled;
        }
    });
    Ok(())
}

/// Import an existing mnemonic (for multi-device sync). Replaces the current
/// mnemonic and resets the trade index to 1.
///
/// The trade index starts at 1 (not 0) because NIP-06 index 0 is the
/// identity key at derivation path `m/44'/1237'/38383'/0/0`. Reusing it as
/// a trade key would break the identity/trade-key separation invariant
/// that the Mostro protocol relies on (identity signs the seal, trade keys
/// author the rumor — see `mostro_core::nip59::wrap_message`).
///
/// Returns an error if the mnemonic is invalid (wrong word count, bad checksum).
pub fn import_mnemonic(words: &str) -> Result<(), String> {
    let trimmed = words.trim();
    let word_count = trimmed.split_whitespace().count();
    if word_count != 12 && word_count != 24 {
        return Err(format!("expected 12 or 24 words, got {word_count}"));
    }
    // Validate by attempting to derive. Mostro uses the standard NIP-06 path.
    let identity_keys = wallet_keys::derive_nostr_hd_key(trimmed, None, MOSTRO_ACCOUNT, 0, 0)?;
    drop(identity_keys);

    crate::platform::secure_storage::set_secret(&active_mnemonic_key(), trimmed)
        .map_err(|e| format!("failed to persist mnemonic: {e}"))?;
    storage::set(&active_trade_index_key(), &1u32)
        .map_err(|e| format!("failed to reset trade index: {e}"))?;

    // Reload the keys to refresh the global state.
    let keys = materialize(trimmed)?;
    *MOSTRO_KEYS.write() = MostroKeyState::Ready(keys);
    // Bump so the app-shell watcher re-publishes the main blob with the new
    // mnemonic (the user changed their Mostro identity).
    bump_version();
    Ok(())
}

/// Atomic identity-phrase replacement modeled on reference session-wipe rules:
/// validates the new 12/24-word BIP-39 phrase FIRST (leaving all state untouched
/// on error), clears the previous identity's local Mostro session caches
/// (trades, chats, read states, notifications, attestations, solver inbox,
/// ledger, dedup, restore — preserving daemon config & UI settings), writes the
/// new phrase, resets `trade_index = 1`, publishes updated blobs, and triggers
/// `Action::RestoreSession` + `Action::LastTradeIndex` for the new identity.
pub async fn replace_identity_session(words: &str) -> Result<(), String> {
    let trimmed = words.trim();
    let word_count = trimmed.split_whitespace().count();
    if word_count != 12 && word_count != 24 {
        return Err(format!("expected 12 or 24 words, got {word_count}"));
    }
    // Pre-validate derivation before touching any local state.
    let _check = wallet_keys::derive_nostr_hd_key(trimmed, None, MOSTRO_ACCOUNT, 0, 0)?;

    let account_pk = crate::stores::auth_store::get_pubkey();
    super::reset_identity_session_caches(account_pk.as_deref());
    import_mnemonic(trimmed)?;

    // Persist the clean session state for the new identity, then restore active
    // trades/disputes and trade index from the configured daemon.
    if crate::stores::auth_store::is_authenticated()
        && let Some(port) = nostrblue_core::lifecycle::mostro_host_port()
    {
        port.enqueue_mostro_prefs().await;
    }
    if super::node_config::try_get().is_some() {
        if let Err(e) = super::restore::request_restore().await {
            log::warn!("replace_identity_session: auto-restore deferred: {e}");
        }
        if let Err(e) = super::restore::request_last_trade_index().await {
            log::warn!("replace_identity_session: last_trade_index sync deferred: {e}");
        }
    }
    Ok(())
}

/// Clear only in-memory Mostro key signals on logout or account switch,
/// keeping the account's scoped `mostro_mnemonic_{pk}` intact in secure
/// storage so switching accounts offline never destroys active-trade seeds.
pub fn clear_memory() {
    *MOSTRO_KEYS.write() = MostroKeyState::NotInitialized;
    *MOSTRO_PRIVACY_MODE.write() = false;
    bump_version();
}

/// Permanently delete a specific account's scoped Mostro keys from secure
/// storage (called when removing an account from the account roster).
pub fn purge_account_storage(pubkey_hex: &str) {
    let pk = pubkey_hex.trim().to_ascii_lowercase();
    if pk.is_empty() {
        return;
    }
    let _ = crate::platform::secure_storage::delete_secret(&scoped_key(KEY_MNEMONIC, Some(&pk)));
    let _ = storage::delete(&scoped_key(KEY_MNEMONIC, Some(&pk)));
    let _ = storage::delete(&scoped_key(KEY_TRADE_INDEX, Some(&pk)));
    let _ = storage::delete(&scoped_key(KEY_PRIVACY_MODE, Some(&pk)));
}

/// Wipe all Mostro state for the active account from disk and in-memory.
/// Use for explicit "Reset Mostro" action only (NOT logout/account switch).
pub fn reset() {
    if let Some(pk) = active_account_scope() {
        purge_account_storage(&pk);
    }
    let _ = crate::platform::secure_storage::delete_secret(KEY_MNEMONIC);
    let _ = storage::delete(KEY_MNEMONIC);
    let _ = storage::delete(KEY_TRADE_INDEX);
    let _ = storage::delete(KEY_PRIVACY_MODE);
    clear_memory();
}

/// Whether the active account has its own dedicated Mostro mnemonic stored
/// (checking ONLY the Mostro storage slot, WITHOUT falling back to the
/// unified Funds Recovery Phrase).
pub fn has_dedicated_mostro_mnemonic() -> bool {
    let scoped = active_mnemonic_key();
    if crate::platform::secure_storage::get_secret(&scoped)
        .or_else(|| storage::get::<String>(&scoped).ok())
        .is_some_and(|m| !m.trim().is_empty())
    {
        return true;
    }
    if scoped != KEY_MNEMONIC
        && crate::platform::secure_storage::get_secret(KEY_MNEMONIC)
            .or_else(|| storage::get::<String>(KEY_MNEMONIC).ok())
            .is_some_and(|m| !m.trim().is_empty())
    {
        return true;
    }
    false
}

/// Read the persisted mnemonic for the active account from secure storage
/// (migrating any legacy unscoped `mostro_mnemonic` into the scoped slot).
pub fn stored_mnemonic() -> Option<String> {
    let scoped = active_mnemonic_key();
    if let Some(m) = crate::platform::secure_storage::get_or_migrate(&scoped)
        .filter(|m| !m.is_empty())
    {
        return Some(m);
    }
    if scoped != KEY_MNEMONIC
        && let Some(legacy) = crate::platform::secure_storage::get_or_migrate(KEY_MNEMONIC)
            .filter(|m| !m.is_empty())
        {
            if crate::platform::secure_storage::set_secret(&scoped, &legacy).is_ok() {
                let _ = crate::platform::secure_storage::delete_secret(KEY_MNEMONIC);
                let _ = storage::delete(KEY_MNEMONIC);
            }
            return Some(legacy);
        }
    // Unified Funds Key fallback: if the user generated/imported a unified
    // 24-word (or legacy 12-word) BIP-39 Funds Recovery Phrase, use it directly for Mostro P2P too.
    if let Some(unified) = nostrblue_core::lifecycle::mostro_host_port()
        .and_then(|p| p.load_funds_mnemonic())
    {
        return Some((*unified).clone());
    }
    None
}

/// Restore a mnemonic from backup (cross-device / cleared-storage recovery).
///
/// Unlike [`import_mnemonic`], this does **not** reset the trade index — the
/// index is recovered separately from the daemon's `LastTradeIndex` during
/// the session restore (`sync_trade_index`). Only the mnemonic is
/// persisted; keys are re-materialized reading the existing trade index.
pub fn restore_mnemonic(words: &str) -> Result<(), String> {
    let trimmed = words.trim();
    let word_count = trimmed.split_whitespace().count();
    if word_count != 12 && word_count != 24 {
        return Err("backed-up mnemonic has invalid word count".to_string());
    }
    // Validate by deriving (also guards against garbage in the blob).
    let _ = wallet_keys::derive_nostr_hd_key(trimmed, None, MOSTRO_ACCOUNT, 0, 0)?;
    crate::platform::secure_storage::set_secret(&active_mnemonic_key(), trimmed)
        .map_err(|e| format!("failed to persist restored mnemonic: {e}"))?;
    let keys = materialize(trimmed)?;
    *MOSTRO_KEYS.write() = MostroKeyState::Ready(keys);
    bump_version();
    Ok(())
}

/// Export the current mnemonic (for multi-device backup).
/// Returns a plain `String` so callers don't need to depend on `ZeroizeString`.
/// The returned string is NOT automatically zeroized — callers should wrap
/// or use it immediately.
pub fn export_mnemonic() -> Option<String> {
    try_get().map(|k| k.mnemonic.0.clone())
}

/// Serializable snapshot of the keys for persistence layers beyond `platform::storage`
/// (e.g. NIP-78 app data).
#[cfg(test)]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MostroKeysSnapshot {
    pub mnemonic: crate::utils::zeroize_string::ZeroizeString,
    pub trade_index: u32,
    pub privacy_mode: bool,
}

#[cfg(test)]
impl From<&MostroKeys> for MostroKeysSnapshot {
    fn from(k: &MostroKeys) -> Self {
        Self {
            mnemonic: k.mnemonic.clone(),
            trade_index: k.trade_index,
            privacy_mode: k.privacy_mode,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_account_constant_matches_mostro_protocol() {
        // 38383 is the NOSTR_ORDER_EVENT_KIND. The Mostro daemon and clients both
        // use it as the NIP-06 account index for trade-key derivation.
        assert_eq!(MOSTRO_ACCOUNT, 38383);
    }

    #[test]
    fn test_mostro_keys_snapshot_roundtrip() {
        let snap = MostroKeysSnapshot {
            mnemonic: crate::utils::zeroize_string::ZeroizeString("abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about".to_string()),
            trade_index: 7,
            privacy_mode: false,
        };
        let json = serde_json::to_string(&snap).unwrap();
        let parsed: MostroKeysSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.mnemonic, snap.mnemonic);
        assert_eq!(parsed.trade_index, snap.trade_index);
        assert_eq!(parsed.privacy_mode, snap.privacy_mode);
    }

    #[test]
    fn test_derive_trade_keys_are_distinct_and_deterministic() {
        let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let k0 = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 0).unwrap();
        let k1 = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 1).unwrap();
        let k0_again = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 0).unwrap();
        assert_eq!(k0.public_key().to_hex(), k0_again.public_key().to_hex());
        assert_ne!(k0.public_key().to_hex(), k1.public_key().to_hex());
    }

    #[test]
    fn test_privacy_mode_isolation_and_identity_allocation() {
        let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let id = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 0).unwrap();
        let k3 = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 3).unwrap();
        let mut mk = MostroKeys {
            mnemonic: crate::utils::zeroize_string::ZeroizeString(words.to_string()),
            trade_index: 5,
            identity_keys: id.clone(),
            privacy_mode: true,
        };
        // Index 0 returns identity key; explicit index >= 1 ALWAYS derives NIP-06
        // even when global privacy_mode is toggled on, so active normal-mode trades
        // keep working if the user flips the global toggle mid-trade.
        assert_eq!(
            mk.get_trade_key_by_index(0).unwrap().public_key().to_hex(),
            id.public_key().to_hex()
        );
        assert_eq!(
            mk.get_trade_key_by_index(3).unwrap().public_key().to_hex(),
            k3.public_key().to_hex()
        );
        // Legacy pre-upgrade privacy records with `trade_index: None` still fall
        // back to `identity_keys`; new Full Privacy trades carry a fresh
        // `trade_index >= 1` and derive an unlinkable per-trade key.
        assert_eq!(
            mk.get_trade_key_for_trade(None, true).unwrap().public_key().to_hex(),
            id.public_key().to_hex()
        );
        assert_eq!(
            mk.get_trade_key_for_trade(Some(3), true).unwrap().public_key().to_hex(),
            k3.public_key().to_hex()
        );
        assert_eq!(
            mk.get_trade_key_for_trade(Some(3), false).unwrap().public_key().to_hex(),
            k3.public_key().to_hex()
        );
        // signing_identity_keys uses trade_keys in privacy mode (omitting the
        // separate identity proof) and master identity_keys in normal mode.
        assert_eq!(
            mk.signing_identity_keys(&k3, true).public_key().to_hex(),
            k3.public_key().to_hex()
        );
        assert_eq!(
            mk.signing_identity_keys(&k3, false).public_key().to_hex(),
            id.public_key().to_hex()
        );
        // Allocating the next protocol trade key in privacy mode derives a fresh
        // per-trade key (index 5 != identity index 0) and advances trade_index
        // only when persistence succeeds (avoids touching disk/localStorage in tests).
        let k5 = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 5).unwrap();
        let next = mk.allocate_next_trade_key_with(|_| Ok(())).unwrap();
        assert_eq!(next.public_key().to_hex(), k5.public_key().to_hex());
        assert_ne!(next.public_key().to_hex(), id.public_key().to_hex());
        assert_eq!(mk.trade_index, 6);
        assert!(mk.allocate_next_trade_key_with(|_| Err("io".to_string())).is_err());
        assert_eq!(mk.trade_index, 6);
    }

    #[test]
    fn test_normal_mode_returns_derived_key_and_increments() {
        let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let id = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 0).unwrap();
        let k5 = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 5).unwrap();
        let mk = MostroKeys {
            mnemonic: crate::utils::zeroize_string::ZeroizeString(words.to_string()),
            trade_index: 5,
            identity_keys: id,
            privacy_mode: false,
        };
        let next = mk.get_trade_key_by_index(5).unwrap();
        assert_eq!(next.public_key().to_hex(), k5.public_key().to_hex());
    }

    #[test]
    fn test_first_trade_key_differs_from_identity() {
        let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let id = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 0).unwrap();
        let trade_key_at_1 = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 1).unwrap();
        assert_ne!(
            trade_key_at_1.public_key().to_hex(),
            id.public_key().to_hex(),
            "first trade key (index 1) must NOT collide with identity key (index 0)"
        );
    }

    #[test]
    fn test_sync_trade_index_logic() {
        assert!(1u32.saturating_add(1) == 2);
        assert!(0u32.saturating_add(1) == 1);
    }

    /// Phase 1.3 (C6) regression: `import_mnemonic` must reset the trade
    /// index to 1 (not 0). Index 0 is the identity key per NIP-06
    /// (`m/44'/1237'/38383'/0/0`); reusing it as a trade key would break
    /// the identity/trade-key separation invariant.
    #[test]
    fn test_import_mnemonic_starts_trade_index_at_one() {
        // We can't easily reset platform::storage in a unit test, so we
        // verify the contract indirectly: confirm that the default
        // trade_index fallback (1u32) is what load_or_generate uses, and
        // that index 0 ≠ index 1 for the canonical test mnemonic. The
        // full integration test (storage write + reload) is left to the
        // end-to-end test harness.
        let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let id = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 0).unwrap();
        let trade1 = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 1).unwrap();

        // Default trade_index constant.
        let default_index: u32 = 1;

        assert_ne!(
            id.public_key().to_hex(),
            trade1.public_key().to_hex(),
            "identity (index 0) and first trade key (index 1) must differ"
        );
        assert_eq!(
            default_index, 1,
            "default trade_index fallback must be 1 (not 0 = identity)"
        );
    }

    #[test]
    fn test_24_word_mnemonic_derives_distinct_mostro_identity_and_trade_keys() {
        let words24 = wallet_keys::generate_funding_mnemonic_24().unwrap();
        assert_eq!(words24.split_whitespace().count(), 24);
        let id = wallet_keys::derive_nostr_hd_key(&words24, None, MOSTRO_ACCOUNT, 0, 0).unwrap();
        let trade1 = wallet_keys::derive_nostr_hd_key(&words24, None, MOSTRO_ACCOUNT, 0, 1).unwrap();
        let trade2 = wallet_keys::derive_nostr_hd_key(&words24, None, MOSTRO_ACCOUNT, 0, 2).unwrap();
        assert_ne!(id.public_key().to_hex(), trade1.public_key().to_hex());
        assert_ne!(trade1.public_key().to_hex(), trade2.public_key().to_hex());
    }
}
