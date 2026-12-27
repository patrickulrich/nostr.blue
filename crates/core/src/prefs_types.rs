//! Shared NIP-78 preference load states, cache key prefixes, and auth-restore
//! readiness signals hoisted into `nostrblue-core` so core stores (`settings_store`,
//! `reactions_store`, `relay`, `account_roster`) do not depend upward on
//! `sidebar_store` or `user_prefs`.

use dioxus::prelude::*;

/// Explicit loading state for NIP-78 replaceable application data.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum Nip78LoadState {
    /// Initial state, not yet attempted
    #[default]
    Pending,
    /// Currently loading from relays
    Loading,
    /// Successfully loaded from relays
    Loaded,
    /// Using defaults (not authenticated, no data found, or parse error)
    LoadedDefaults,
    /// Network/fetch error - candidate for retry when relay connects
    Failed(String),
}

impl Nip78LoadState {
    /// Returns true if data is ready (loaded, defaults, or pending with defaults)
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Loaded | Self::LoadedDefaults | Self::Pending)
    }

    /// Returns true if load failed and should be retried
    pub fn is_failed(&self) -> bool {
        matches!(self, Self::Failed(_))
    }

    /// Returns true if currently loading (prevents duplicate loads)
    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Loading)
    }
}

/// localStorage key prefix for the main unified preference blob (namespaced with pubkey).
pub const PREFS_CACHE_PREFIX: &str = "nostr.blue/prefs/";
/// localStorage key prefix for the Mostro unified preference blob (namespaced with pubkey).
pub const MOSTRO_PREFS_CACHE_PREFIX: &str = "nostr.blue/p2p/";

/// Timestamp (`created_at`) of the newest main prefs event applied in this session.
pub static USER_PREFS_CREATED_AT: GlobalSignal<Option<u64>> = Signal::global(|| None);

/// Load-state for the main unified preference blob.
pub static USER_PREFS_STATE: GlobalSignal<Nip78LoadState> =
    Signal::global(Nip78LoadState::default);

/// True from process start until `restore_session_async` has returned.
pub static AUTH_RESTORING: GlobalSignal<bool> = Signal::global(|| true);
