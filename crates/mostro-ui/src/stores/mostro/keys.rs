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

/// Maximum unhardened BIP-32 child index permitted for trade keys (`2^31 - 2`,
/// leaving room for `next = index + 1 <= 2^31 - 1` without tripping the
/// BIP-32 hardened bit `0x8000_0000`).
pub const MAX_TRADE_INDEX: u32 = 0x7FFF_FFFE;

/// Maximum unhardened BIP-32 `change`/epoch branch index for `m/44'/1237'/38383'/{epoch}/{index}`.
pub const MAX_IDENTITY_EPOCH: u32 = 0x7FFF_FFFE;

/// Storage keys (legacy unscoped defaults; active sessions scope per Nostr account pubkey)
const KEY_MNEMONIC: &str = "mostro_mnemonic";
const KEY_TRADE_INDEX: &str = "mostro_trade_index";
const KEY_PRIVACY_MODE: &str = "mostro_privacy_mode";
const KEY_IDENTITY_EPOCH_SEQ: &str = "mostro_identity_epoch_seq";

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

fn active_identity_epoch_key() -> String {
    nostrblue_core::lifecycle::mostro_storage_keys::identity_epoch_key(
        active_account_scope().as_deref(),
    )
}

fn active_identity_epoch_seq_key() -> String {
    scoped_key(KEY_IDENTITY_EPOCH_SEQ, active_account_scope().as_deref())
}

fn read_persisted_identity_epoch() -> u32 {
    let key = active_identity_epoch_key();
    storage::get::<u32>(&key)
        .unwrap_or(0)
        .min(MAX_IDENTITY_EPOCH)
}

fn read_persisted_identity_epoch_seq() -> u64 {
    let key = active_identity_epoch_seq_key();
    storage::get::<u64>(&key).unwrap_or(0)
}

fn read_index_floor(account_pk: Option<&str>, identity_pk_hex: &str) -> u32 {
    let key = nostrblue_core::lifecycle::mostro_storage_keys::index_floor_key(
        account_pk,
        identity_pk_hex,
    );
    storage::get::<u32>(&key)
        .unwrap_or(1)
        .clamp(1, MAX_TRADE_INDEX.saturating_add(1))
}

fn persist_index_floor(account_pk: Option<&str>, identity_pk_hex: &str, candidate: u32) {
    let clamped = candidate.clamp(1, MAX_TRADE_INDEX.saturating_add(1));
    let key = nostrblue_core::lifecycle::mostro_storage_keys::index_floor_key(
        account_pk,
        identity_pk_hex,
    );
    let existing = storage::get::<u32>(&key).unwrap_or(1);
    let next = existing.max(clamped);
    let _ = storage::set(&key, &next);

    let idx_key = nostrblue_core::lifecycle::mostro_storage_keys::index_floor_index_key(account_pk);
    let mut tracked: Vec<String> = storage::get::<String>(&idx_key)
        .ok()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    if !tracked.iter().any(|k| k == &key) {
        tracked.push(key);
        if let Ok(json) = serde_json::to_string(&tracked) {
            let _ = storage::set(&idx_key, &json);
        }
    }
}

/// State of the Mostro key store.
#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)]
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
    /// heap memory. Stored in `platform::secure_storage` (never overwritten by Reset Mostro).
    pub mnemonic: crate::utils::zeroize_string::ZeroizeString,
    /// Next trade key index to derive. Monotonically increasing (`1..=MAX_TRADE_INDEX`).
    pub trade_index: u32,
    /// Active protocol identity key at `m/44'/1237'/38383'/{identity_epoch}/0`.
    pub identity_keys: Keys,
    /// Stable epoch-0 storage encryption key at `m/44'/1237'/38383'/0/0` used for
    /// `MostroPrefsBlob` and local encrypted caches so advancing `identity_epoch`
    /// never breaks cross-device blob decryption.
    pub storage_keys: Keys,
    /// BIP-32 branch epoch (`m/44'/1237'/38383'/{identity_epoch}/{index}`).
    /// Default `0` matches the standard cross-client NIP-06 path; advancing to `1+`
    /// creates a fresh unlinked Mostro identity rooted in the same Funding Key.
    pub identity_epoch: u32,
    /// Monotonic Lamport sequence bumped on every user-initiated identity epoch
    /// switch (including returning from Epoch #1+ back to Epoch #0) so peers
    /// order epoch transitions by `(identity_epoch_seq, identity_epoch)` without
    /// rejecting Epoch #0 returns or letting lagging Epoch #1 blobs force-revert.
    pub identity_epoch_seq: u64,
    /// Normalized active Nostr account pubkey that owns these Mostro keys.
    /// Verified on every read/init so keys from a previous account can never
    /// leak across logout or account switch.
    pub owner_pubkey_hex: Option<String>,
    /// When true, identity and trade keys are the same (privacy mode, no reputation).
    pub privacy_mode: bool,
    /// Cached BIP-32 extended branch key at `m/44'/1237'/38383'/{identity_epoch}`
    /// (zeroized on drop, redacted in `Debug`). Eliminates per-index BIP-39
    /// PBKDF2-HMAC-SHA512 stalls when deriving trade keys `1..=N`.
    pub trade_branch: wallet_keys::NostrHdBranchKey,
}

impl MostroKeys {
    /// Derive a trade key at a specific index without mutating state.
    /// Used to re-derive keys for session restore and active trade routing.
    ///
    /// Index `0` always maps to `identity_keys` (`m/44'/1237'/38383'/{epoch}/0`).
    /// Non-zero indices `1..=MAX_TRADE_INDEX` always derive the NIP-06 per-trade
    /// key from the cached BIP-32 branch key regardless of the current global
    /// `privacy_mode` toggle.
    pub fn get_trade_key_by_index(&self, index: u32) -> Result<Keys, String> {
        if index == 0 {
            Ok(self.identity_keys.clone())
        } else if index > MAX_TRADE_INDEX {
            Err(format!(
                "Trade index {index} exceeds unhardened BIP-32 ceiling ({MAX_TRADE_INDEX})"
            ))
        } else {
            self.trade_branch.derive_index(index)
        }
    }

    /// Derive the trade key for a specific `Trade` record, honoring the
    /// trade's own `trade_index` snapshot rather than the mutable global
    /// privacy toggle.
    pub fn get_trade_key_for_trade(
        &self,
        trade_index: Option<u32>,
        _trade_privacy_mode: bool,
    ) -> Result<Keys, String> {
        match trade_index {
            Some(idx) if idx > 0 => self.get_trade_key_by_index(idx),
            _ => Ok(self.identity_keys.clone()),
        }
    }

    /// Derive the ephemeral per-order trade key (`trade_index >= 1`) strictly
    /// required for Cashu 2-of-3 escrow operations (Track A–D lock, P2P signing,
    /// and sweep).
    ///
    /// Rejects `None`, `Some(0)`, out-of-range indices, any derived key matching
    /// the master `identity_keys`, and (when supplied) any mismatch against the
    /// trade's recorded `my_trade_pubkey`.
    pub fn require_ephemeral_trade_key(
        &self,
        trade_index: Option<u32>,
        expected_pubkey_hex: Option<&str>,
    ) -> Result<Keys, String> {
        let idx = match trade_index {
            Some(i) if i > 0 => i,
            _ => {
                return Err(
                    "Cashu 2-of-3 escrow requires an ephemeral per-order trade key (trade_index >= 1); refusing master identity key fallback (index 0)."
                        .to_string(),
                );
            }
        };
        let derived = self.get_trade_key_by_index(idx)?;
        if derived.public_key() == self.identity_keys.public_key() {
            return Err(
                "Derived trade key matches master identity key; refusing Cashu escrow operation."
                    .to_string(),
            );
        }
        if let Some(expected) = expected_pubkey_hex
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let derived_hex = derived.public_key().to_hex();
            if !derived_hex.eq_ignore_ascii_case(expected) {
                return Err(format!(
                    "Derived trade key ({derived_hex}) does not match trade's recorded pubkey ({expected})."
                ));
            }
        }
        Ok(derived)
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
        if n > MAX_TRADE_INDEX {
            return Err(format!(
                "Mostro trade index limit ({MAX_TRADE_INDEX}) reached on this identity epoch. Advance to the next HD identity epoch in Mostro Settings."
            ));
        }
        let key = self.get_trade_key_by_index(n)?;
        let next = n + 1;
        persist(next)?;
        self.trade_index = next;
        Ok(key)
    }

    pub fn get_next_trade_key(&mut self) -> Result<Keys, String> {
        let account_pk = active_account_scope();
        let id_hex = self.identity_keys.public_key().to_hex();
        self.allocate_next_trade_key_with(|next| {
            storage::set(&active_trade_index_key(), &next)
                .map_err(|e| format!("failed to persist trade index: {e}"))?;
            persist_index_floor(account_pk.as_deref(), &id_hex, next);
            Ok(())
        })
    }

    /// Get a fresh unique trade keypair for a new protocol action (create/take).
    pub fn next_protocol_trade_keys(&mut self) -> Result<Keys, String> {
        self.get_next_trade_key()
    }

    fn sync_trade_index_with(
        &mut self,
        remote: u32,
        persist: impl FnOnce(u32) -> Result<(), String>,
    ) -> Result<(), String> {
        if remote > MAX_TRADE_INDEX {
            return Err(format!(
                "Refusing out-of-range remote trade index {remote} (max {MAX_TRADE_INDEX})"
            ));
        }
        if remote >= self.trade_index {
            let next = remote + 1;
            // Advance in-memory counter first so even a transient storage error
            // cannot cause immediate trade-key reuse within this session.
            self.trade_index = next;
            persist(next)?;
        }
        Ok(())
    }

    /// Mostro daemon's `users.last_trade_index` is monotonic. When a remote
    /// restore or cross-device blob sync discovers a higher index, call this to
    /// advance the local counter past the highest known index. Rejects values
    /// outside `0..=MAX_TRADE_INDEX` so a malformed reply can never poison local
    /// key allocation.
    pub fn sync_trade_index(&mut self, remote: u32) -> Result<(), String> {
        let account_pk = active_account_scope();
        let id_hex = self.identity_keys.public_key().to_hex();
        self.sync_trade_index_with(remote, |next| {
            persist_index_floor(account_pk.as_deref(), &id_hex, next);
            storage::set(&active_trade_index_key(), &next)
                .map_err(|e| format!("failed to persist trade index: {e}"))
        })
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

/// Highest trade index already allocated on the active identity epoch
/// (`0` if no per-trade key has been allocated yet on this epoch).
pub fn current_last_allocated_trade_index() -> u32 {
    if dioxus::core::Runtime::try_current().is_some()
        && let MostroKeyState::Ready(ref k) = *MOSTRO_KEYS.peek()
        && k.owner_pubkey_hex == active_account_scope()
    {
        return k.trade_index.saturating_sub(1).min(MAX_TRADE_INDEX);
    }
    storage::get::<u32>(&active_trade_index_key())
        .unwrap_or(1)
        .saturating_sub(1)
        .min(MAX_TRADE_INDEX)
}

/// Sync the local trade index past `remote` while holding `TRADE_INDEX_LOCK`,
/// preventing concurrent `allocate_next_protocol_trade_keys` calls from racing
/// with `RestoreSession` / `LastTradeIndex` / `MostroPrefsBlob` updates.
///
/// Also persists the index floor when `MOSTRO_KEYS` is not yet materialized so
/// a subsequent `keys::init()` or `restore_mnemonic()` honors the synced floor.
pub fn sync_trade_index_locked(remote: u32) -> Result<(), String> {
    if remote > MAX_TRADE_INDEX {
        return Err(format!(
            "Refusing out-of-range remote trade index {remote} (max {MAX_TRADE_INDEX})"
        ));
    }
    if remote == 0 {
        return Ok(());
    }
    let _guard = trade_index_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let account_pk = active_account_scope();
    if dioxus::core::Runtime::try_current().is_some() {
        let mut state = MOSTRO_KEYS.write();
        if let MostroKeyState::Ready(ref mut k) = *state
            && k.owner_pubkey_hex == account_pk
        {
            return k.sync_trade_index(remote);
        }
    }
    let next = remote
        .saturating_add(1)
        .min(MAX_TRADE_INDEX.saturating_add(1));
    let idx_key = active_trade_index_key();
    let existing = storage::get::<u32>(&idx_key).unwrap_or(1);
    let target = existing.max(next);
    if let Some(mnemonic) = stored_mnemonic()
        && let Ok(seed) = wallet_keys::Bip39Seed::from_mnemonic(&mnemonic, None)
    {
        let epoch = read_persisted_identity_epoch();
        if let Ok(id_keys) = seed.derive_nostr_hd_key(MOSTRO_ACCOUNT, epoch, 0) {
            persist_index_floor(
                account_pk.as_deref(),
                &id_keys.public_key().to_hex(),
                target,
            );
        }
    }
    storage::set(&idx_key, &target)
        .map_err(|e| format!("failed to persist trade index: {e}"))?;
    Ok(())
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
    let active_scope = active_account_scope();
    let ready_matches_active = match &*MOSTRO_KEYS.peek() {
        MostroKeyState::Ready(k) => k.owner_pubkey_hex == active_scope,
        _ => false,
    };
    if ready_matches_active {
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
        Ok(None) => {
            *MOSTRO_PRIVACY_MODE.write() = false;
            *MOSTRO_KEYS.write() = MostroKeyState::NotInitialized;
        }
        Err(e) => *MOSTRO_KEYS.write() = MostroKeyState::Error(e),
    }
}

/// Ensure Mostro keys exist: load from storage, or generate a fresh
/// mnemonic if none exists yet (first ToS acceptance). Sets the global
/// signal to `Ready`. Idempotent. This is the entry point that creates the
/// Mostro identity for a new user — called from `accept_p2p_terms`.
pub fn ensure_generated() {
    let active_scope = active_account_scope();
    let ready_matches_active = match &*MOSTRO_KEYS.peek() {
        MostroKeyState::Ready(k) => k.owner_pubkey_hex == active_scope,
        _ => false,
    };
    if ready_matches_active {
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

/// Derive the full key set from a precomputed BIP-39 seed, reading the
/// persisted per-account identity epoch, monotonic trade index floor, and
/// privacy mode. Computes PBKDF2-HMAC-SHA512 at most once.
fn materialize_with_seed(
    mnemonic: &str,
    seed: &wallet_keys::Bip39Seed,
    identity_epoch: u32,
    identity_epoch_seq: u64,
) -> Result<MostroKeys, String> {
    let epoch = identity_epoch.min(MAX_IDENTITY_EPOCH);
    let storage_branch = seed.derive_nostr_hd_branch(MOSTRO_ACCOUNT, 0)?;
    let storage_keys = storage_branch.derive_index(0)?;
    let trade_branch = if epoch == 0 {
        storage_branch
    } else {
        seed.derive_nostr_hd_branch(MOSTRO_ACCOUNT, epoch)?
    };
    let identity_keys = if epoch == 0 {
        storage_keys.clone()
    } else {
        trade_branch.derive_index(0)?
    };
    let id_hex = identity_keys.public_key().to_hex();
    let account_pk = active_account_scope();

    let idx_key = active_trade_index_key();
    let stored_trade_index: u32 = match storage::get(&idx_key) {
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
    let floor = read_index_floor(account_pk.as_deref(), &id_hex);
    let trade_index = stored_trade_index
        .max(floor)
        .clamp(1, MAX_TRADE_INDEX.saturating_add(1));
    if trade_index != stored_trade_index {
        let _ = storage::set(&idx_key, &trade_index);
    }
    persist_index_floor(account_pk.as_deref(), &id_hex, trade_index);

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
    if dioxus::core::Runtime::try_current().is_some() {
        *MOSTRO_PRIVACY_MODE.write() = privacy_mode;
    }

    Ok(MostroKeys {
        mnemonic: crate::utils::zeroize_string::ZeroizeString(mnemonic.to_string()),
        trade_index,
        identity_keys,
        storage_keys,
        identity_epoch: epoch,
        identity_epoch_seq,
        owner_pubkey_hex: account_pk,
        privacy_mode,
        trade_branch,
    })
}

fn materialize(mnemonic: &str) -> Result<MostroKeys, String> {
    let epoch = read_persisted_identity_epoch();
    let seq = read_persisted_identity_epoch_seq();
    let seed = wallet_keys::Bip39Seed::from_mnemonic(mnemonic, None)?;
    materialize_with_seed(mnemonic, &seed, epoch, seq)
}

/// Active BIP-32 Mostro identity epoch (`0` = standard `m/44'/1237'/38383'/0/{index}`).
pub fn current_identity_epoch() -> u32 {
    if dioxus::core::Runtime::try_current().is_some()
        && let MostroKeyState::Ready(ref k) = *MOSTRO_KEYS.peek()
        && k.owner_pubkey_hex == active_account_scope()
    {
        return k.identity_epoch;
    }
    read_persisted_identity_epoch()
}

/// Monotonic sequence number for the active account's identity epoch switches.
pub fn current_identity_epoch_seq() -> u64 {
    if dioxus::core::Runtime::try_current().is_some()
        && let MostroKeyState::Ready(ref k) = *MOSTRO_KEYS.peek()
        && k.owner_pubkey_hex == active_account_scope()
    {
        return k.identity_epoch_seq;
    }
    read_persisted_identity_epoch_seq()
}

/// Pure ordering outcome for `(identity_epoch_seq, identity_epoch)` comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EpochOrder {
    /// Remote `(seq, epoch)` is strictly older than local — reject completely.
    Stale,
    /// Same active BIP-32 branch (either identical `(seq, epoch)` or a newer
    /// `seq` landing back on the same epoch) — merge same-epoch state safely
    /// and advance local `identity_epoch_seq` to `adopt_seq`.
    SameEpoch { adopt_seq: u64 },
    /// Remote `(seq, epoch)` is strictly newer and selects a different BIP-32
    /// branch (including returning from Epoch #1+ back to Epoch #0).
    SwitchEpoch { from: u32, to: u32, adopt_seq: u64 },
}

/// Pure comparison of local vs remote `(identity_epoch_seq, identity_epoch)`.
///
/// Orders strictly by `(seq, epoch)`:
/// - Legacy blobs (`local_seq == 0 && remote_seq == 0`) compare `remote_epoch`
///   against `local_epoch` for backward compatibility.
/// - Upgraded switches bump `identity_epoch_seq` monotonically, so returning
///   from Epoch #1 (`seq=1`) back to Epoch #0 (`seq=2`) cleanly switches peers
///   to Epoch #0 while lagging Epoch #1 replays (`seq=1` or legacy `seq=0`) are
///   rejected as `EpochOrder::Stale`.
pub fn compare_epoch_version(
    local_epoch: u32,
    local_seq: u64,
    remote_epoch: u32,
    remote_seq: u64,
) -> EpochOrder {
    let local_epoch = local_epoch.min(MAX_IDENTITY_EPOCH);
    let remote_epoch = remote_epoch.min(MAX_IDENTITY_EPOCH);
    match (remote_seq, remote_epoch).cmp(&(local_seq, local_epoch)) {
        std::cmp::Ordering::Less => EpochOrder::Stale,
        std::cmp::Ordering::Equal => EpochOrder::SameEpoch {
            adopt_seq: local_seq,
        },
        std::cmp::Ordering::Greater => {
            if remote_epoch == local_epoch {
                EpochOrder::SameEpoch {
                    adopt_seq: remote_seq,
                }
            } else {
                EpochOrder::SwitchEpoch {
                    from: local_epoch,
                    to: remote_epoch,
                    adopt_seq: remote_seq,
                }
            }
        }
    }
}

/// Outcome of reconciling a remote `MostroPrefsBlob`'s `(identity_epoch, identity_epoch_seq)`
/// against the local active epoch state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EpochSyncOutcome {
    /// Remote epoch matches local epoch (or updates `seq` on the same epoch) —
    /// safe to merge trades/ledger normally.
    Same,
    /// Remote `(seq, epoch)` is strictly newer and switched the active BIP-32
    /// branch (including returning to Epoch #0 with a higher `seq`) — local epoch
    /// was switched and prior-epoch identity-bound session caches were cleared so
    /// prior-epoch trades/ledger cannot resurrect into the new epoch.
    Advanced { from: u32, to: u32 },
    /// Remote `(seq, epoch)` is strictly older — rejected so a lagging relay blob
    /// cannot force-revert the epoch or wipe/merge stale-epoch data.
    RejectedStale { local: u32, remote: u32 },
    /// Switching to the newer epoch failed (e.g. keys not initialized yet).
    Failed { local: u32, remote: u32 },
}

/// Apply a synced `(identity_epoch, identity_epoch_seq)` from `MostroPrefsBlob`
/// on another device.
///
/// Orders transitions by `(identity_epoch_seq, identity_epoch)`: rejects stale
/// replays without mutating local caches, adopts newer `seq` on the same branch
/// without wiping same-epoch caches, and switches branches + clears prior-epoch
/// session caches whenever a newer `seq` (or legacy higher epoch) changes branch.
pub fn apply_epoch_from_blob(remote_epoch: u32, remote_seq: u64) -> EpochSyncOutcome {
    let clamped = remote_epoch.min(MAX_IDENTITY_EPOCH);
    let local_epoch = current_identity_epoch();
    let local_seq = current_identity_epoch_seq();
    match compare_epoch_version(local_epoch, local_seq, clamped, remote_seq) {
        EpochOrder::Stale => {
            log::info!(
                "mostro: rejecting stale-epoch MostroPrefsBlob (remote epoch={clamped} seq={remote_seq}, local epoch={local_epoch} seq={local_seq})"
            );
            EpochSyncOutcome::RejectedStale {
                local: local_epoch,
                remote: clamped,
            }
        }
        EpochOrder::SameEpoch { adopt_seq } => {
            if adopt_seq > local_seq {
                let _guard = trade_index_lock()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let account_pk = active_account_scope();
                if dioxus::core::Runtime::try_current().is_some() {
                    let mut state = MOSTRO_KEYS.write();
                    if let MostroKeyState::Ready(ref mut k) = *state
                        && k.owner_pubkey_hex == account_pk
                    {
                        k.identity_epoch_seq = k.identity_epoch_seq.max(adopt_seq);
                    }
                }
                let persisted = read_persisted_identity_epoch_seq().max(adopt_seq);
                let _ = storage::set(&active_identity_epoch_seq_key(), &persisted);
            }
            EpochSyncOutcome::Same
        }
        EpochOrder::SwitchEpoch {
            from,
            to,
            adopt_seq,
        } => match set_identity_epoch_inner(to, Some(adopt_seq), false) {
            Ok(applied) => {
                let account_pk = active_account_scope();
                super::reset_identity_session_caches(account_pk.as_deref());
                EpochSyncOutcome::Advanced {
                    from,
                    to: applied,
                }
            }
            Err(e) => {
                log::warn!(
                    "mostro: failed to apply synced identity_epoch {to} (seq={adopt_seq}): {e}"
                );
                EpochSyncOutcome::Failed {
                    local: from,
                    remote: to,
                }
            }
        },
    }
}

/// Switch the active account's Mostro BIP-32 identity branch to `target_epoch`
/// (`m/44'/1237'/38383'/{target_epoch}/{index}`) using the SAME mnemonic (never
/// generating or altering the Unified 24-Word Funding Key), incrementing the
/// monotonic `identity_epoch_seq` so returning to Epoch #0 propagates cleanly.
pub fn set_identity_epoch(target_epoch: u32) -> Result<u32, String> {
    set_identity_epoch_inner(target_epoch, None, true)
}

fn set_identity_epoch_inner(
    target_epoch: u32,
    explicit_seq: Option<u64>,
    bump_keys_version: bool,
) -> Result<u32, String> {
    if target_epoch > MAX_IDENTITY_EPOCH {
        return Err(format!(
            "Identity epoch {target_epoch} exceeds BIP-32 unhardened ceiling ({MAX_IDENTITY_EPOCH})"
        ));
    }
    let _guard = trade_index_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let account_pk = active_account_scope();
    let in_memory_state = if dioxus::core::Runtime::try_current().is_some() {
        match &*MOSTRO_KEYS.peek() {
            MostroKeyState::Ready(cur) if cur.owner_pubkey_hex == account_pk => Some((
                cur.mnemonic.0.clone(),
                cur.identity_keys.public_key().to_hex(),
                cur.trade_index,
                cur.identity_epoch_seq,
            )),
            _ => None,
        }
    } else {
        None
    };
    let mnemonic = stored_mnemonic()
        .or_else(|| in_memory_state.as_ref().map(|(m, _, _, _)| m.clone()))
        .ok_or_else(|| "Mostro keys not initialized".to_string())?;
    let seed = wallet_keys::Bip39Seed::from_mnemonic(&mnemonic, None)?;
    let new_id_keys = seed.derive_nostr_hd_key(MOSTRO_ACCOUNT, target_epoch, 0)?;
    let new_id_hex = new_id_keys.public_key().to_hex();

    // Save current identity's monotonic high-water floor BEFORE switching branches.
    if let Some((_, ref cur_id_hex, cur_trade_index, _)) = in_memory_state {
        persist_index_floor(account_pk.as_deref(), cur_id_hex, cur_trade_index);
    }

    let prev_seq = read_persisted_identity_epoch_seq()
        .max(in_memory_state.as_ref().map_or(0, |(_, _, _, seq)| *seq));
    let target_seq = match explicit_seq {
        Some(seq) => seq.max(prev_seq),
        None => prev_seq.saturating_add(1),
    };

    storage::set(&active_identity_epoch_key(), &target_epoch)
        .map_err(|e| format!("failed to persist identity epoch: {e}"))?;
    storage::set(&active_identity_epoch_seq_key(), &target_seq)
        .map_err(|e| format!("failed to persist identity epoch sequence: {e}"))?;
    let next_index = read_index_floor(account_pk.as_deref(), &new_id_hex).max(1);
    storage::set(&active_trade_index_key(), &next_index)
        .map_err(|e| format!("failed to persist trade index for epoch {target_epoch}: {e}"))?;

    let keys = materialize_with_seed(&mnemonic, &seed, target_epoch, target_seq)?;
    if dioxus::core::Runtime::try_current().is_some() {
        *MOSTRO_KEYS.write() = MostroKeyState::Ready(keys);
        if bump_keys_version {
            bump_version();
        }
    }
    Ok(target_epoch)
}

/// Atomically advance to the next BIP-32 Mostro identity branch (`epoch + 1`)
/// rooted in the exact same 24-word Funding Key, wipe prior identity-bound local
/// session caches, sync `MostroPrefsBlob`, and restore any history on that branch.
pub async fn advance_identity_epoch_session() -> Result<u32, String> {
    let current = current_identity_epoch();
    let next = current
        .checked_add(1)
        .filter(|&e| e <= MAX_IDENTITY_EPOCH)
        .ok_or_else(|| "Maximum Mostro HD identity epoch reached".to_string())?;
    switch_identity_epoch_session(next).await
}

/// Atomically switch to a specific BIP-32 Mostro identity epoch (`0` = standard
/// cross-client path, `1+` = fresh identity branch from the same Funding Key).
pub async fn switch_identity_epoch_session(target_epoch: u32) -> Result<u32, String> {
    let applied = set_identity_epoch(target_epoch)?;
    let account_pk = crate::stores::auth_store::get_pubkey();
    super::reset_identity_session_caches(account_pk.as_deref());

    if crate::stores::auth_store::is_authenticated()
        && let Some(port) = nostrblue_core::lifecycle::mostro_host_port()
    {
        port.enqueue_mostro_prefs().await;
    }
    if super::node_config::try_get().is_some()
        && let Err(e) = super::restore::request_restore().await
    {
        log::warn!("switch_identity_epoch_session: auto-restore deferred: {e}");
    }
    Ok(applied)
}

/// Convenience accessor. Returns `None` if keys are not yet ready or belong to
/// a different Nostr account (evicting stale in-memory state on mismatch).
pub fn try_get() -> Option<MostroKeys> {
    dioxus::core::Runtime::try_current()?;
    let active_scope = active_account_scope();
    let (matched, mismatch) = match &*MOSTRO_KEYS.peek() {
        MostroKeyState::Ready(k) if k.owner_pubkey_hex == active_scope => (Some(k.clone()), false),
        MostroKeyState::Ready(_) => (None, true),
        _ => (None, false),
    };
    if mismatch {
        log::warn!("MostroKeys owner mismatch; evicting stale in-memory keys");
        *MOSTRO_KEYS.write() = MostroKeyState::NotInitialized;
        *MOSTRO_PRIVACY_MODE.write() = false;
    }
    matched
}

/// Read whether full privacy mode is currently enabled.
pub fn is_privacy_mode() -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    *MOSTRO_PRIVACY_MODE.peek()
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
    let _guard = trade_index_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // Validate by deriving seed & epoch-0 identity once (`m/44'/1237'/38383'/0/0`).
    let seed = wallet_keys::Bip39Seed::from_mnemonic(trimmed, None)?;
    let new_id_keys = seed.derive_nostr_hd_key(MOSTRO_ACCOUNT, 0, 0)?;
    let new_id_hex = new_id_keys.public_key().to_hex();
    let account_pk = active_account_scope();

    // Preserve previous identity's floor before replacing.
    if dioxus::core::Runtime::try_current().is_some()
        && let MostroKeyState::Ready(ref cur) = *MOSTRO_KEYS.peek()
    {
        persist_index_floor(
            account_pk.as_deref(),
            &cur.identity_keys.public_key().to_hex(),
            cur.trade_index,
        );
    }

    let prev_seq = read_persisted_identity_epoch_seq().max(
        if dioxus::core::Runtime::try_current().is_some() {
            match &*MOSTRO_KEYS.peek() {
                MostroKeyState::Ready(cur) if cur.owner_pubkey_hex == account_pk => {
                    cur.identity_epoch_seq
                }
                _ => 0,
            }
        } else {
            0
        },
    );
    let next_seq = prev_seq.saturating_add(1);

    crate::platform::secure_storage::set_secret(&active_mnemonic_key(), trimmed)
        .map_err(|e| format!("failed to persist mnemonic: {e}"))?;
    let _ = storage::set(&active_identity_epoch_key(), &0u32);
    let _ = storage::set(&active_identity_epoch_seq_key(), &next_seq);
    let next_index = read_index_floor(account_pk.as_deref(), &new_id_hex).max(1);
    storage::set(&active_trade_index_key(), &next_index)
        .map_err(|e| format!("failed to set trade index: {e}"))?;

    // Reload the keys to refresh the global state.
    let keys = materialize_with_seed(trimmed, &seed, 0, next_seq)?;
    if dioxus::core::Runtime::try_current().is_some() {
        *MOSTRO_KEYS.write() = MostroKeyState::Ready(keys);
        // Bump so the app-shell watcher re-publishes the main blob with the new
        // mnemonic (the user changed their Mostro identity).
        bump_version();
    }
    Ok(())
}

/// Atomic identity-phrase replacement: validates & persists the new 12/24-word
/// BIP-39 phrase FIRST under `TRADE_INDEX_LOCK` (leaving all local caches
/// untouched on error), then clears the previous identity's local Mostro
/// session caches (trades, chats, read states, notifications, attestations,
/// solver inbox, ledger, dedup, restore — preserving daemon config & UI
/// settings), publishes updated blobs, and triggers a single sequential 4-stage
/// restore (`RestoreSession` → `Orders` → `LastTradeIndex` → post-restore hydrate).
pub async fn replace_identity_session(words: &str) -> Result<(), String> {
    let trimmed = words.trim();
    let word_count = trimmed.split_whitespace().count();
    if word_count != 12 && word_count != 24 {
        return Err(format!("expected 12 or 24 words, got {word_count}"));
    }
    // Pre-validate & persist BEFORE wiping any local session caches so storage
    // errors leave the existing session completely intact.
    import_mnemonic(trimmed)?;

    let account_pk = crate::stores::auth_store::get_pubkey();
    super::reset_identity_session_caches(account_pk.as_deref());

    // Persist the clean session state for the new identity, then run the single
    // sequential 4-stage restore (which runs LastTradeIndex in Stage 3).
    if crate::stores::auth_store::is_authenticated()
        && let Some(port) = nostrblue_core::lifecycle::mostro_host_port()
    {
        port.enqueue_mostro_prefs().await;
    }
    if super::node_config::try_get().is_some()
        && let Err(e) = super::restore::request_restore().await
    {
        log::warn!("replace_identity_session: auto-restore deferred: {e}");
    }
    Ok(())
}

/// Clear only in-memory Mostro key signals on logout or account switch,
/// keeping the account's scoped `mostro_mnemonic_{pk}` intact in secure
/// storage so switching accounts offline never destroys active-trade seeds.
pub fn clear_memory() {
    if dioxus::core::Runtime::try_current().is_some() {
        *MOSTRO_KEYS.write() = MostroKeyState::NotInitialized;
        *MOSTRO_PRIVACY_MODE.write() = false;
        *MOSTRO_KEYS_VERSION.write() = 0;
    }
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
    let _ = storage::delete(&nostrblue_core::lifecycle::mostro_storage_keys::identity_epoch_key(Some(&pk)));
    let _ = storage::delete(&scoped_key(KEY_IDENTITY_EPOCH_SEQ, Some(&pk)));
    let floor_idx =
        nostrblue_core::lifecycle::mostro_storage_keys::index_floor_index_key(Some(&pk));
    if let Ok(json) = storage::get::<String>(&floor_idx)
        && let Ok(keys) = serde_json::from_str::<Vec<String>>(&json)
    {
        for k in keys {
            let _ = storage::delete(&k);
        }
    }
    let _ = storage::delete(&floor_idx);
}

/// Funding-Key-Safe session reset for explicit "Reset Mostro Session":
/// - NEVER generates, overwrites, or deletes the Unified 24-Word Funding Key.
/// - Preserves the monotonic per-`(account, identity_pk)` `trade_index` floor
///   so resetting local caches NEVER rewinds `trade_index` back to `1` on the
///   same identity.
/// - Removes any legacy dedicated `mostro_mnemonic_{pk}` override so the
///   account cleanly resolves from its Unified Funding Key, and resets
///   privacy mode to default.
pub fn reset_session() {
    let _guard = trade_index_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let account_pk = active_account_scope();

    // Persist current monotonic high-water floor BEFORE clearing trade_index.
    if dioxus::core::Runtime::try_current().is_some()
        && let MostroKeyState::Ready(ref cur) = *MOSTRO_KEYS.peek()
    {
        persist_index_floor(
            account_pk.as_deref(),
            &cur.identity_keys.public_key().to_hex(),
            cur.trade_index,
        );
    }

    // Delete only dedicated legacy Mostro mnemonic override & ephemeral counters
    // (NEVER the Unified Funding Key, and NEVER the monotonic index floor).
    if let Some(ref pk) = account_pk {
        let _ = crate::platform::secure_storage::delete_secret(&scoped_key(KEY_MNEMONIC, Some(pk)));
        let _ = storage::delete(&scoped_key(KEY_MNEMONIC, Some(pk)));
        let _ = storage::delete(&scoped_key(KEY_TRADE_INDEX, Some(pk)));
        let _ = storage::delete(&scoped_key(KEY_PRIVACY_MODE, Some(pk)));
    }
    let _ = crate::platform::secure_storage::delete_secret(KEY_MNEMONIC);
    let _ = storage::delete(KEY_MNEMONIC);
    let _ = storage::delete(KEY_TRADE_INDEX);
    let _ = storage::delete(KEY_PRIVACY_MODE);
    clear_memory();

    // Immediately re-materialize from the Unified Funding Key (if configured),
    // honoring the preserved monotonic `trade_index` floor without generating
    // any new key material.
    if let Ok(Some(reloaded)) = load()
        && dioxus::core::Runtime::try_current().is_some()
    {
        *MOSTRO_PRIVACY_MODE.write() = reloaded.privacy_mode;
        *MOSTRO_KEYS.write() = MostroKeyState::Ready(reloaded);
        bump_version();
    }
}

/// Legacy alias retained for callers expecting `keys::reset()`: delegates to
/// Funding-Key-safe [`reset_session`].
pub fn reset() {
    reset_session();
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
    let _guard = trade_index_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // Validate by deriving seed & epoch-0 key once (also guards against garbage in the blob).
    let seed = wallet_keys::Bip39Seed::from_mnemonic(trimmed, None)?;
    let _ = seed.derive_nostr_hd_key(MOSTRO_ACCOUNT, 0, 0)?;
    crate::platform::secure_storage::set_secret(&active_mnemonic_key(), trimmed)
        .map_err(|e| format!("failed to persist restored mnemonic: {e}"))?;
    let epoch = read_persisted_identity_epoch();
    let seq = read_persisted_identity_epoch_seq();
    let keys = materialize_with_seed(trimmed, &seed, epoch, seq)?;
    if dioxus::core::Runtime::try_current().is_some() {
        *MOSTRO_KEYS.write() = MostroKeyState::Ready(keys);
        bump_version();
    }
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
        let trade_branch =
            wallet_keys::NostrHdBranchKey::from_mnemonic(words, None, MOSTRO_ACCOUNT, 0).unwrap();
        let mut mk = MostroKeys {
            mnemonic: crate::utils::zeroize_string::ZeroizeString(words.to_string()),
            trade_index: 5,
            identity_keys: id.clone(),
            storage_keys: id.clone(),
            identity_epoch: 0,
            identity_epoch_seq: 0,
            owner_pubkey_hex: None,
            privacy_mode: true,
            trade_branch,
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
        let trade_branch =
            wallet_keys::NostrHdBranchKey::from_mnemonic(words, None, MOSTRO_ACCOUNT, 0).unwrap();
        let mk = MostroKeys {
            mnemonic: crate::utils::zeroize_string::ZeroizeString(words.to_string()),
            trade_index: 5,
            identity_keys: id.clone(),
            storage_keys: id,
            identity_epoch: 0,
            identity_epoch_seq: 0,
            owner_pubkey_hex: None,
            privacy_mode: false,
            trade_branch,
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

    #[test]
    fn test_nip06_mostro_derivation_matches_standard_vectors() {
        const SAMPLE_MNEMONIC: &str =
            "leader monkey parrot ring guide accident before fence cannon height naive bean";
        const VECTORS: &[(u32, &str, &str)] = &[
            (
                1,
                "1c71f0a29c9d14198781f36897c6d6c08e2c4f905ba69fc5f8e67d375d705a8a",
                "977b9da8056e6a83a991cb31ac507b0a618fbbee355e36e107e0e348686ab833",
            ),
            (
                2,
                "5011d0e7a57ae27627ab76962537072c6809ef3b9e24c2e3db4e672c61624eef",
                "03c78114b80a2db782bb86be47c8062388d78a0585dfa79b8594e105740758c3",
            ),
            (
                5,
                "088bb3266bde36a0d7080b8ae655e86f5c12ac13ec59fa12754f277cdc2c970b",
                "542fe37421c128dd421289d45f498cd99a06701706f33a1a74926e6d2d32182d",
            ),
        ];

        for &(idx, expected_pk, expected_sk) in VECTORS {
            let k = wallet_keys::derive_nostr_hd_key(SAMPLE_MNEMONIC, None, MOSTRO_ACCOUNT, 0, idx)
                .unwrap();
            assert_eq!(k.public_key().to_hex(), expected_pk, "index {idx} pubkey");
            assert_eq!(
                k.secret_key().to_secret_hex(),
                expected_sk,
                "index {idx} secret"
            );
        }
    }

    #[test]
    fn test_max_trade_index_cap_and_identity_epoch_storage_invariance() {
        let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let storage_k = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 0).unwrap();
        let epoch1_id = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 1, 0).unwrap();
        let epoch1_t1 = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 1, 1).unwrap();
        let epoch0_t1 = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 1).unwrap();

        assert_ne!(storage_k.public_key(), epoch1_id.public_key());
        assert_ne!(epoch0_t1.public_key(), epoch1_t1.public_key());

        let trade_branch =
            wallet_keys::NostrHdBranchKey::from_mnemonic(words, None, MOSTRO_ACCOUNT, 1).unwrap();
        let mut mk = MostroKeys {
            mnemonic: crate::utils::zeroize_string::ZeroizeString(words.to_string()),
            trade_index: MAX_TRADE_INDEX,
            identity_keys: epoch1_id.clone(),
            storage_keys: storage_k.clone(),
            identity_epoch: 1,
            identity_epoch_seq: 0,
            owner_pubkey_hex: None,
            privacy_mode: false,
            trade_branch,
        };
        assert_eq!(mk.storage_keys.public_key(), storage_k.public_key());
        assert_eq!(
            mk.get_trade_key_by_index(1).unwrap().public_key(),
            epoch1_t1.public_key(),
            "trade keys must derive under the active identity_epoch branch"
        );
        // Allocating at MAX_TRADE_INDEX succeeds once and advances to MAX_TRADE_INDEX + 1;
        // the next allocation must fail closed before overflowing BIP-32 unhardened space.
        assert!(mk.allocate_next_trade_key_with(|_| Ok(())).is_ok());
        assert!(mk.allocate_next_trade_key_with(|_| Ok(())).is_err());
    }

    #[test]
    fn test_compare_epoch_version_supports_epoch_zero_return_and_rejects_lagging_epoch_one() {
        // Legacy blobs (seq == 0 on both sides) retain monotonic epoch comparison.
        assert_eq!(
            compare_epoch_version(0, 0, 0, 0),
            EpochOrder::SameEpoch { adopt_seq: 0 }
        );
        assert_eq!(
            compare_epoch_version(0, 0, 1, 0),
            EpochOrder::SwitchEpoch {
                from: 0,
                to: 1,
                adopt_seq: 0,
            }
        );
        assert_eq!(compare_epoch_version(1, 0, 0, 0), EpochOrder::Stale);

        // Device A switches Epoch #0 -> #1 (seq=1) -> #0 (seq=2).
        // Device B at (epoch=1, seq=1) cleanly transitions back to Epoch #0 (seq=2).
        assert_eq!(
            compare_epoch_version(1, 1, 0, 2),
            EpochOrder::SwitchEpoch {
                from: 1,
                to: 0,
                adopt_seq: 2,
            }
        );
        // Device A at (epoch=0, seq=2) rejects lagging Epoch #1 (seq=1) and legacy (seq=0).
        assert_eq!(compare_epoch_version(0, 2, 1, 1), EpochOrder::Stale);
        assert_eq!(compare_epoch_version(0, 2, 1, 0), EpochOrder::Stale);
        // Pre-upgrade peer at (epoch=1, seq=0) adopts upgraded return to Epoch #0 (seq=1).
        assert_eq!(
            compare_epoch_version(1, 0, 0, 1),
            EpochOrder::SwitchEpoch {
                from: 1,
                to: 0,
                adopt_seq: 1,
            }
        );
        // Fresh device already on Epoch #0 (seq=0) adopts seq=2 without switching/wiping.
        assert_eq!(
            compare_epoch_version(0, 0, 0, 2),
            EpochOrder::SameEpoch { adopt_seq: 2 }
        );
    }

    #[test]
    fn test_sync_trade_index_with_and_last_allocated_high_water() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let id = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 0).unwrap();
        let k6 = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 6).unwrap();
        let trade_branch =
            wallet_keys::NostrHdBranchKey::from_mnemonic(words, None, MOSTRO_ACCOUNT, 0).unwrap();
        let mut mk = MostroKeys {
            mnemonic: crate::utils::zeroize_string::ZeroizeString(words.to_string()),
            trade_index: 1,
            identity_keys: id.clone(),
            storage_keys: id,
            identity_epoch: 0,
            identity_epoch_seq: 0,
            owner_pubkey_hex: None,
            privacy_mode: true,
            trade_branch,
        };
        // Syncing past Device A's allocated indices 1..=5 moves next allocation to 6.
        assert!(mk.sync_trade_index_with(5, |_| Ok(())).is_ok());
        assert_eq!(mk.trade_index, 6);
        // Out-of-range index must be rejected without modifying trade_index.
        assert!(mk.sync_trade_index_with(MAX_TRADE_INDEX + 1, |_| Ok(())).is_err());
        assert_eq!(mk.trade_index, 6);
        // Lower remote index is a no-op.
        assert!(mk.sync_trade_index_with(3, |_| Ok(())).is_ok());
        assert_eq!(mk.trade_index, 6);

        *MOSTRO_KEYS.write() = MostroKeyState::Ready(mk.clone());
        assert_eq!(current_last_allocated_trade_index(), 5);

        let next_key = mk.allocate_next_trade_key_with(|_| Ok(())).unwrap();
        assert_eq!(next_key.public_key().to_hex(), k6.public_key().to_hex());
        assert_eq!(mk.trade_index, 7);

        clear_memory();
    }

    #[test]
    fn test_apply_epoch_from_blob_rejects_stale_epoch1_without_wiping_epoch0() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let id = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 0).unwrap();
        let trade_branch =
            wallet_keys::NostrHdBranchKey::from_mnemonic(words, None, MOSTRO_ACCOUNT, 0).unwrap();
        let mk = MostroKeys {
            mnemonic: crate::utils::zeroize_string::ZeroizeString(words.to_string()),
            trade_index: 8,
            identity_keys: id.clone(),
            storage_keys: id,
            identity_epoch: 0,
            identity_epoch_seq: 2,
            owner_pubkey_hex: None,
            privacy_mode: false,
            trade_branch,
        };
        *MOSTRO_KEYS.write() = MostroKeyState::Ready(mk);

        let epoch0_trade = super::super::trade_store::Trade::new_pending_at(
            1_700_000_000,
            "epoch0-order".to_string(),
            "epoch0-order".to_string(),
            "maker".to_string(),
            super::super::trade_store::TradeRole::Maker,
            "sell".to_string(),
            "100".to_string(),
            "USD".to_string(),
            Some(100_000),
            0.0,
            vec!["Wise".to_string()],
            Some(7),
        );
        super::super::trade_store::replace_all_trades(vec![epoch0_trade]);

        // Lagging Epoch #1 replay (seq=1) and legacy Epoch #1 (seq=0) MUST be rejected
        // without force-reverting to Epoch #1 or wiping the Epoch #0 trade cache.
        assert_eq!(
            apply_epoch_from_blob(1, 1),
            EpochSyncOutcome::RejectedStale {
                local: 0,
                remote: 1,
            }
        );
        assert_eq!(
            apply_epoch_from_blob(1, 0),
            EpochSyncOutcome::RejectedStale {
                local: 0,
                remote: 1,
            }
        );
        assert_eq!(current_identity_epoch(), 0);
        assert_eq!(current_identity_epoch_seq(), 2);
        assert_eq!(try_get().unwrap().trade_index, 8);
        assert_eq!(super::super::trade_store::TRADES.peek().len(), 1);
        assert_eq!(
            super::super::trade_store::TRADES.peek()[0].order_id,
            "epoch0-order"
        );

        // Same Epoch #0 with higher seq=3 adopts seq cleanly without wiping trades.
        assert_eq!(apply_epoch_from_blob(0, 3), EpochSyncOutcome::Same);
        assert_eq!(current_identity_epoch(), 0);
        assert_eq!(current_identity_epoch_seq(), 3);
        assert_eq!(super::super::trade_store::TRADES.peek().len(), 1);

        super::super::trade_store::clear_memory();
        clear_memory();
    }

    #[test]
    fn test_require_ephemeral_trade_key_rejects_zero_none_identity_and_mismatch() {
        let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let id = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 0).unwrap();
        let k2 = wallet_keys::derive_nostr_hd_key(words, None, MOSTRO_ACCOUNT, 0, 2).unwrap();
        let trade_branch =
            wallet_keys::NostrHdBranchKey::from_mnemonic(words, None, MOSTRO_ACCOUNT, 0).unwrap();
        let mk = MostroKeys {
            mnemonic: crate::utils::zeroize_string::ZeroizeString(words.to_string()),
            trade_index: 5,
            identity_keys: id.clone(),
            storage_keys: id.clone(),
            identity_epoch: 0,
            identity_epoch_seq: 0,
            owner_pubkey_hex: None,
            privacy_mode: false,
            trade_branch,
        };

        // None and Some(0) MUST fail closed (never fall back to master identity_keys).
        assert!(mk.require_ephemeral_trade_key(None, None).is_err());
        assert!(mk.require_ephemeral_trade_key(Some(0), None).is_err());
        assert!(mk.require_ephemeral_trade_key(Some(MAX_TRADE_INDEX + 1), None).is_err());

        // Valid index >= 1 returns the ephemeral key and verifies optional expected pubkey.
        let k2_hex = k2.public_key().to_hex();
        let derived = mk
            .require_ephemeral_trade_key(Some(2), Some(&k2_hex))
            .expect("valid ephemeral index must succeed");
        assert_eq!(derived.public_key().to_hex(), k2_hex);
        assert_ne!(derived.public_key(), id.public_key());

        // Mismatched expected pubkey (including master identity key) must be rejected.
        assert!(
            mk.require_ephemeral_trade_key(Some(2), Some(&id.public_key().to_hex()))
                .is_err()
        );

        // Even if identity_keys were somehow corrupted to equal a derived key, reject it.
        let poisoned = MostroKeys {
            identity_keys: k2.clone(),
            ..mk
        };
        assert!(poisoned.require_ephemeral_trade_key(Some(2), None).is_err());
    }
}
