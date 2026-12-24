//! Unified NIP-78 encrypted preference blobs.
//!
//! Consolidates ~11 separate kind 30078 d-tags into two encrypted blobs:
//!
//! - [`blob::UserPrefsBlob`] at `nostr.blue/prefs` — encrypted via NIP-44 to
//!   self using the **main signer** (async). Contains app settings, sidebar
//!   layout, reaction presets, AI credentials, notification read-pointer,
//!   and terms-acceptance flags.
//!
//! - [`mostro_blob::MostroPrefsBlob`] at `nostr.blue/p2p` — encrypted via
//!   NIP-44 to self using the **Mostro identity key** (sync, always-local
//!   NIP-06 keypair — see `private_app_data.rs`). Contains Mostro settings,
//!   node config, and a bounded (last-50) trade history with archival
//!   spillover at `nostr.blue/p2p/trades-archive`.
//!
//! ## Architecture
//!
//! The module follows a reactive-pipeline architecture, adapted to
//! Dioxus signals:
//!
//! 1. **Cache bootstrap** (sync): read localStorage at boot for instant UI.
//! 2. **Relay fetch** (async, gated on `wait_for_user_relays`): fetch the
//!    blob from the user's NIP-65 outbox relays using quorum-EOSE early-exit.
//! 3. **Decrypt + apply**: event-id dedup → `tokio::sync::Mutex`-guarded
//!    decrypt → per-field diff into existing GlobalSignals.
//! 4. **Persistent subscription**: live updates for cross-device sync.
//! 5. **Debounced save**: 2 s coalescence window + flush-on-route-leave +
//!    flush-on-logout. Self-published events are tracked via
//!    `LAST_PUBLISHED_EVENT_ID` so the subscription handler can skip
//!    phantom-decrypt prompts on NIP-07/46/55.
//!
//! ## Two blobs, one implementation
//!
//! Everything that differs between the two blobs is either data — the
//! d-tag, the cache prefix, the debounce, the signals holding its markers:
//! a [`BlobSlot`] — or one of the five [`PrefsBlob`] methods (which signals
//! it persists, which key encrypts it). `load`, `save` and `sidecar` are
//! each written once, generically over the blob type; the load, save and
//! subscription paths used to exist twice, once per blob.
//!
//! ## Encryption tracks
//!
//! The split between async (main signer) and sync (Mostro key) is forced by
//! the SDK: `nip44::encrypt_with_rng` needs a raw `SecretKey` (only the
//! Mostro identity key has one); external signers (NIP-07/46/55) must go
//! through the async `NostrSigner::nip44_encrypt` path.
//!
//! ## Migration
//!
//! The unified blobs are the record. At login they are read first; the
//! legacy per-store d-tags are read only where a blob did not supply the
//! data ([`migration`] has the order and the reason it matters). Every
//! save writes the unified blob.

// Phase 0: foundational infrastructure not yet wired into the app.
// These items become live in Phase 1 (dual-read migration).

pub mod apply;
pub mod blob;
pub mod encrypt;
pub mod load;
pub mod migration;
#[cfg(feature = "mostro")]
pub mod mostro_blob;
pub mod save;
pub mod sidecar;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use dioxus::prelude::*;

use apply::BlobSource;

/// Re-export `Nip78LoadState` for convenience. Defined in `sidebar_store`
/// today; will be hoisted here during Phase 4 cleanup.
pub use crate::stores::ui::sidebar_store::Nip78LoadState;

/// d-tag for the main unified preference blob.
pub const PREFS_D_TAG: &str = "nostr.blue/prefs";
/// d-tag for the Mostro unified preference blob.
pub const MOSTRO_PREFS_D_TAG: &str = "nostr.blue/p2p";
/// Maximum number of trades kept in the active Mostro blob.
/// This is the UI-visible cap on the synced trade history
/// (`MostroPrefsBlob::bound_trades` bounds with it).
#[cfg_attr(not(any(feature = "mostro", test)), allow(dead_code))]
pub const MAX_RECENT_TRADES: usize = 50;

/// Sidebar schema version written into new blobs. Matches
/// `SidebarPreferencesData::default()` / `migrate_to_v2` (the v2 format
/// lists every sidebar item); the snapshot previously copied the unrelated
/// app-settings version here.
pub const SIDEBAR_SCHEMA_VERSION: u32 = 2;

/// localStorage key prefix (namespaced with pubkey at runtime).
pub const PREFS_CACHE_PREFIX: &str = "nostr.blue/prefs/";
/// localStorage key prefix for Mostro blob (namespaced with pubkey).
pub const MOSTRO_PREFS_CACHE_PREFIX: &str = "nostr.blue/p2p/";

// ─── Global signals ─────────────────────────────────────────────────────

/// Event-id of the last event we successfully applied (from any source).
/// Used for event-id dedup in `apply::apply_if_newer`.
pub static USER_PREFS_EVENT_ID: GlobalSignal<Option<nostr::event::EventId>> = Signal::global(|| None);
/// Timestamp (`created_at`) of the newest main prefs event applied in this session.
pub static USER_PREFS_CREATED_AT: GlobalSignal<Option<u64>> = Signal::global(|| None);
/// Event-id of the most recent event *we* published. The subscription
/// handler checks this to skip phantom-decrypt prompts on NIP-07/46/55
/// (self-published events echo back via the subscription).
pub static LAST_PUBLISHED_EVENT_ID: GlobalSignal<Option<nostr::event::EventId>> = Signal::global(|| None);
/// Load-state for the main blob.
pub static USER_PREFS_STATE: GlobalSignal<Nip78LoadState> =
    Signal::global(Nip78LoadState::default);

/// Same signals for the Mostro blob.
pub static MOSTRO_PREFS_EVENT_ID: GlobalSignal<Option<nostr::event::EventId>> = Signal::global(|| None);
pub static MOSTRO_PREFS_CREATED_AT: GlobalSignal<Option<u64>> = Signal::global(|| None);
pub static LAST_PUBLISHED_MOSTRO_EVENT_ID: GlobalSignal<Option<nostr::event::EventId>> =
    Signal::global(|| None);
pub static MOSTRO_PREFS_LOAD_STATE: GlobalSignal<Nip78LoadState> =
    Signal::global(Nip78LoadState::default);

/// Maximum number of self-published event IDs retained per slot to prevent
/// phantom-decrypt prompts and same-second echo rollbacks when multiple saves
/// fire back-to-back.
const RECENT_PUBLISHED_RING_CAP: usize = 16;

static RECENT_MAIN_PUBLISHED_IDS: LazyLock<Mutex<VecDeque<nostr::event::EventId>>> =
    LazyLock::new(|| Mutex::new(VecDeque::with_capacity(RECENT_PUBLISHED_RING_CAP)));
static RECENT_MOSTRO_PUBLISHED_IDS: LazyLock<Mutex<VecDeque<nostr::event::EventId>>> =
    LazyLock::new(|| Mutex::new(VecDeque::with_capacity(RECENT_PUBLISHED_RING_CAP)));

/// Clear per-slot rings of recently published event IDs (called on logout /
/// account switch).
pub fn clear_recent_published_ids() {
    RECENT_MAIN_PUBLISHED_IDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    RECENT_MOSTRO_PUBLISHED_IDS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// The live cross-device subscription of each blob (see `sidecar`).
static MAIN_SUBSCRIPTION: GlobalSignal<
    Option<crate::stores::subscription_manager::SpawnedSubscription>,
> = Signal::global(|| None);
static MOSTRO_SUBSCRIPTION: GlobalSignal<
    Option<crate::stores::subscription_manager::SpawnedSubscription>,
> = Signal::global(|| None);

/// True from process start until `restore_session_async` has returned
/// (`main.rs` flips it on both the success and failure paths).
///
/// `auth_store::get_pubkey()` is populated from localStorage synchronously
/// at boot, so "has a pubkey" says nothing about whether a signer will
/// attach: that is only known once the session restore finished (or the
/// client failed to initialise). Components that gate on a signer should
/// wait for `!auth_restoring()` before concluding "no signer" and falling
/// back to logged-out behaviour during the boot window.
pub static AUTH_RESTORING: GlobalSignal<bool> = Signal::global(|| true);

// ─── Slot descriptor + blob trait ───────────────────────────────────────

/// An owned future. The trait's encrypt and decrypt run on either the async
/// main signer or the sync Mostro key; a trait method needs one signature.
pub type BoxFuture<T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + 'static>>;

/// Everything that differs between the two preference blobs and is not
/// code: where the blob lives, how it is cached, how long its saves wait,
/// and the signals that record its markers.
///
/// The differences that *are* code live on [`PrefsBlob`].
#[derive(Clone, Copy)]
pub struct BlobSlot {
    /// Short name for logs (`"main"`, `"mostro"`).
    pub name: &'static str,
    /// d-tag of the kind 30078 event.
    pub d_tag: &'static str,
    /// localStorage key prefix of the decrypted-blob cache (per pubkey).
    pub cache_prefix: &'static str,
    /// How long a save waits for further edits before publishing.
    pub debounce: Duration,
    /// Name of the debounce task in panic logs.
    pub debounce_task: &'static str,
    /// Event id of the last event applied from this slot.
    pub event_id: &'static GlobalSignal<Option<nostr::event::EventId>>,
    /// Timestamp (`created_at` secs) of the newest event applied from this slot.
    pub event_created_at: &'static GlobalSignal<Option<u64>>,
    /// Event id of the most recent event *we* published from this slot.
    pub last_published: &'static GlobalSignal<Option<nostr::event::EventId>>,
    /// Ring buffer of the last 16 event ids published from this slot so
    /// rapid back-to-back or same-second self-echoes never roll back newer edits.
    pub recent_published: &'static LazyLock<Mutex<VecDeque<nostr::event::EventId>>>,
    /// Load state of this slot.
    pub load_state: &'static GlobalSignal<Nip78LoadState>,
    /// The slot's live cross-device subscription.
    pub subscription: &'static GlobalSignal<Option<crate::stores::subscription_manager::SpawnedSubscription>>,
}

impl BlobSlot {
    /// Record an event id that we just published for this slot.
    pub fn record_published(&self, id: nostr::event::EventId) {
        *self.last_published.write() = Some(id);
        let mut ring = self
            .recent_published
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !ring.contains(&id) {
            if ring.len() >= RECENT_PUBLISHED_RING_CAP {
                ring.pop_front();
            }
            ring.push_back(id);
        }
    }

    /// Return true if `id` is one of the recent events we published in this session.
    pub fn was_recently_published(&self, id: &nostr::event::EventId) -> bool {
        if self.last_published.peek().as_ref() == Some(id) {
            return true;
        }
        self.recent_published
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(id)
    }
}

/// `GlobalSignal` is not `Debug` (it is only ever used through a
/// reference), so the descriptor prints what identifies a slot.
impl std::fmt::Debug for BlobSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BlobSlot")
            .field("name", &self.name)
            .field("d_tag", &self.d_tag)
            .field("cache_prefix", &self.cache_prefix)
            .field("debounce", &self.debounce)
            .finish()
    }
}

/// The slot of [`blob::UserPrefsBlob`] (`nostr.blue/prefs`).
///
/// 2 s debounce: the signer round-trip is expensive on NIP-07/46/55, so
/// rapid edits coalesce into one encrypt + publish.
pub const MAIN_SLOT: BlobSlot = BlobSlot {
    name: "main",
    d_tag: PREFS_D_TAG,
    cache_prefix: PREFS_CACHE_PREFIX,
    debounce: Duration::from_millis(2000),
    debounce_task: "user_prefs_main_debounce",
    event_id: &USER_PREFS_EVENT_ID,
    event_created_at: &USER_PREFS_CREATED_AT,
    last_published: &LAST_PUBLISHED_EVENT_ID,
    recent_published: &RECENT_MAIN_PUBLISHED_IDS,
    load_state: &USER_PREFS_STATE,
    subscription: &MAIN_SUBSCRIPTION,
};

/// The slot of [`mostro_blob::MostroPrefsBlob`] (`nostr.blue/p2p`).
///
/// 500 ms debounce: sync encryption, no signer round-trip, so a tighter
/// window is affordable.
pub const MOSTRO_SLOT: BlobSlot = BlobSlot {
    name: "mostro",
    d_tag: MOSTRO_PREFS_D_TAG,
    cache_prefix: MOSTRO_PREFS_CACHE_PREFIX,
    debounce: Duration::from_millis(500),
    debounce_task: "user_prefs_mostro_debounce",
    event_id: &MOSTRO_PREFS_EVENT_ID,
    event_created_at: &MOSTRO_PREFS_CREATED_AT,
    last_published: &LAST_PUBLISHED_MOSTRO_EVENT_ID,
    recent_published: &RECENT_MOSTRO_PUBLISHED_IDS,
    load_state: &MOSTRO_PREFS_LOAD_STATE,
    subscription: &MOSTRO_SUBSCRIPTION,
};

/// What the two preference blobs have in common, so that one implementation
/// can load, save and subscribe for either of them.
pub trait PrefsBlob:
    serde::Serialize + serde::de::DeserializeOwned + Clone + Send + Sync + Sized + 'static
{
    /// The slot this blob is stored in.
    const SLOT: BlobSlot;

    /// Read the GlobalSignals this blob persists.
    fn snapshot() -> Self;

    /// Fail-closed snapshot used by all remote NIP-78 publish paths.
    ///
    /// Returns `Err` if secure storage / keystore lookups fail (or Web vault is
    /// locked) so a transient backend error can never publish an empty/wiped
    /// recovery mnemonic or secret list over the user's remote NIP-78 blob.
    fn try_snapshot() -> Result<Self, String> {
        Ok(Self::snapshot())
    }

    /// Write the blob back into those GlobalSignals.
    fn apply(&self, source: BlobSource);

    /// Serialize and encrypt for the slot's key, as a kind 30078 event
    /// builder carrying the slot's d-tag.
    fn seal(&self) -> BoxFuture<Result<nostr::event::EventBuilder, String>>;

    /// Decrypt and parse the content of one of the slot's events.
    fn open(content: String) -> BoxFuture<Result<Self, String>>;

    /// Return a copy stripped of secret credentials before writing to plaintext
    /// `platform::storage` cache (`localStorage` / `settings.json`).
    fn sanitized_for_local_cache(&self) -> Self {
        self.clone()
    }

    /// The slot's save queue (see [`save`]).
    fn queue() -> save::Queue<Self>;
}
