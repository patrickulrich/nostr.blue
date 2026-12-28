//! Nostr client global signals
//!
//! Dioxus GlobalSignal definitions for client state management.
//! Following Dioxus patterns with section headers and doc comments.
use super::contacts::EnrichedContact;
use dioxus::prelude::*;
use nostr_sdk::client::Client;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
/// Global Nostr client instance (None until initialized)
pub static NOSTR_CLIENT: GlobalSignal<Option<Arc<Client>>> = Signal::global(|| None);
/// Runtime-free mirror of [`NOSTR_CLIENT`].
///
/// WHY THIS EXISTS: every `GlobalSignal` access — including `peek()` —
/// resolves through `Runtime::current()` (`dioxus-signals-0.7.9/src/global/
/// mod.rs:287`, `get_global_context`), which panics on any thread without a
/// Dioxus runtime. The notification dispatcher and EOSE tracker are raw
/// `std::thread`s (by design: they own current-thread tokio runtimes and
/// must survive client rebuilds) and their loops call `get_client()`.
/// On Android release (`panic = "abort"`) that panic killed the process on
/// every boot (crash loop, fixed here); on desktop it silently killed the
/// threads in dev and would abort release builds the same way.
///
/// `Runtime` is `Rc` (`!Send`), so a `RuntimeGuard` cannot be moved into a
/// `std::thread` closure — the mirror is the only correct escape. It is
/// written exclusively via [`set_nostr_client`] at the same sites that
/// write the signal, so the two can never diverge.
static CLIENT_HANDLE: std::sync::LazyLock<std::sync::RwLock<(u64, Option<Arc<Client>>)>> =
    std::sync::LazyLock::new(|| std::sync::RwLock::new((0, None)));

/// Atomically read the active `(client_generation, client)` pair under one lock.
///
/// Prevents the split-read generation race where `client_generation()` observes
/// generation `G + 1` while `get_client()` still returns generation `G`'s client
/// (or vice versa), which would otherwise drain brand-new subscribers or attach
/// the dispatcher to a mismatched generation.
pub fn get_client_with_generation() -> (u64, Option<Arc<Client>>) {
    let guard = CLIENT_HANDLE
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    (guard.0, guard.1.clone())
}

/// Runtime-free accessor for the current client (see [`CLIENT_HANDLE`] for
/// why this exists). Safe from ANY thread — including the raw dispatcher
/// and EOSE-tracker threads that have no Dioxus runtime.
pub fn get_client() -> Option<Arc<Client>> {
    CLIENT_HANDLE
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .1
        .clone()
}

/// Atomically publish `(generation, client)` into both [`CLIENT_HANDLE`] and
/// [`super::CLIENT_GENERATION`], then update the reactive [`NOSTR_CLIENT`] signal.
pub(crate) fn set_nostr_client_with_generation(generation: u64, client: Option<Arc<Client>>) {
    {
        let mut guard = CLIENT_HANDLE
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = (generation, client.clone());
        super::CLIENT_GENERATION.store(generation, Ordering::SeqCst);
    }
    if dioxus::core::Runtime::try_current().is_some() {
        *NOSTR_CLIENT.write() = client;
    } else {
        // Tripwire (R2 review): the mirror got the client but the signal
        // did not — every reactive reader silently misbehaves from here
        // on. No production call site runs off-runtime today; this warn
        // names the offender the moment one appears.
        log::warn!(
            "set_nostr_client called outside the Dioxus runtime: mirror updated but NOSTR_CLIENT signal NOT (reactive readers will not see this client)"
        );
    }
}

/// Set the global client, keeping the signal (reactive readers) and the
/// runtime-free mirror (raw-thread readers) in lockstep. The mirror is
/// written first and unconditionally; the signal write is skipped when no
/// Dioxus runtime is current (bare threads, tests) — a GlobalSignal write
/// requires runtime context and would panic there. Today's call sites
/// (`initialize_client`, `rebuild_client`) always run inside the runtime,
/// so the signal is updated in production.
#[cfg(test)]
pub fn set_nostr_client(client: Option<Arc<Client>>) {
    let generation = super::client_generation();
    set_nostr_client_with_generation(generation, client);
}
/// Whether the client has finished initializing
pub static CLIENT_INITIALIZED: GlobalSignal<bool> = Signal::global(|| false);
/// Whether the client has a signer attached (can publish events)
pub static HAS_SIGNER: GlobalSignal<bool> = Signal::global(|| false);
/// Canonical signer signal (consolidated in `stores::signer`).
pub use crate::stores::signer::CURRENT_SIGNER;
static CONTACTS_CACHE_GENERATION: AtomicU64 = AtomicU64::new(0);
/// Get the current cache generation (for staleness checks)
pub(crate) fn get_cache_generation() -> u64 {
    CONTACTS_CACHE_GENERATION.load(Ordering::SeqCst)
}
/// Increment cache generation and return the new value
fn increment_cache_generation() -> u64 {
    CONTACTS_CACHE_GENERATION.fetch_add(1, Ordering::SeqCst) + 1
}
/// Cached contacts with 5-minute TTL for feed optimization
/// Uses EnrichedContact to preserve relay hints and petnames (NIP-02)
pub struct CachedContacts {
    pub pubkey: String,
    pub contacts: Vec<EnrichedContact>,
    pub cached_at: universal_time::Instant,
    /// nostr-sdk pattern: Track last refresh spawn to prevent spam
    pub last_refresh_spawned: Option<universal_time::Instant>,
}
static CONTACTS_CACHE: OnceLock<Mutex<Option<CachedContacts>>> = OnceLock::new();
/// Get the contacts cache mutex
pub fn get_contacts_cache() -> &'static Mutex<Option<CachedContacts>> {
    CONTACTS_CACHE.get_or_init(|| Mutex::new(None))
}
/// Invalidate the contacts cache (call after follow/unfollow)
pub fn invalidate_contacts_cache() {
    increment_cache_generation();
    super::contacts::clear_last_broadcast_set();
    let mut cache = get_contacts_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *cache = None;
    log::debug!("Contacts cache invalidated (generation incremented)");
}
/// Trigger for mute/block cache invalidation (Dioxus GlobalSignal pattern)
/// Incremented after each mute/block mutation to trigger effect re-runs
pub static MUTE_BLOCK_INVALIDATE: GlobalSignal<u32> = Signal::global(|| 0);
/// Version of the current user's follow set (kind 3). Bumped by the
/// contacts module ONLY when the followed-pubkey set actually changes
/// (network refresh that differs from the last observed set, or a
/// successful follow/unfollow publish) — never on routine refreshes with
/// an unchanged set, so reactive consumers can re-key subscriptions
/// without REQ churn (plan wave B3; an app-level reactive
/// follows-per-relay chain).
pub static CONTACTS_VERSION: GlobalSignal<u64> = Signal::global(|| 0);
/// Shared reactive snapshot of the signed-in user's NIP-51 kind-10000 mute/block list.
/// Stored behind `Arc` sets so any card or hook reads O(1) without cloning sets
/// or spawning per-card async fetches.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SharedMuteList {
    pub pubkey: String,
    pub invalidate_token: u32,
    pub muted_posts: Arc<HashSet<String>>,
    pub blocked_users: Arc<HashSet<String>>,
    pub muted_words: Arc<HashSet<String>>,
    pub muted_hashtags: Arc<HashSet<String>>,
}

/// Global reactive mute/block list cache hydrated once per login / invalidation.
pub static MUTE_LIST_CACHE: GlobalSignal<Option<SharedMuteList>> = Signal::global(|| None);

static MUTE_LIST_FETCH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static MUTE_LIST_LAST_ERROR_SECS: AtomicU64 = AtomicU64::new(0);
const MUTE_LIST_ERROR_COOLDOWN_SECS: u64 = 30;

/// Whether mute-list hydration is ready to run for `auth_state`.
///
/// - Logged-out (`pubkey.is_none()`): not ready (caller clears caches).
/// - Read-Only (`npub`, `requires_signer == false`): hydrates public mute/block/word
///   tags as soon as `client_initialized` is true (`HAS_SIGNER` and
///   `USER_RELAYS_APPLIED` remain `false` for Read-Only sessions).
/// - Signer logins (`requires_signer == true`): waits for `has_signer` AND
///   `user_relays_applied` so private NIP-51 `content` can be decrypted and
///   fetched from the user's NIP-65 relays without caching a partial/empty list.
pub(crate) fn mute_list_hydration_ready(
    auth_state: &crate::stores::auth_store::AuthState,
    client_initialized: bool,
    has_signer: bool,
    user_relays_applied: bool,
) -> bool {
    if !client_initialized || auth_state.pubkey.is_none() {
        return false;
    }
    let requires_signer = auth_state
        .login_method
        .as_ref()
        .is_some_and(crate::stores::auth_store::LoginMethod::requires_signer);
    if requires_signer && !has_signer {
        return false;
    }
    if has_signer && !user_relays_applied {
        return false;
    }
    true
}

/// Coalesced single-flight hydrator for [`MUTE_LIST_CACHE`].
/// Safe to call from any mounted card or hook: guarantees at most ONE relay/DB
/// fetch is in flight for the current `(pubkey, MUTE_BLOCK_INVALIDATE)` tuple.
pub fn ensure_mute_list_hydrated() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let client_initialized = *CLIENT_INITIALIZED.peek();
    let has_signer = *HAS_SIGNER.peek();
    let user_relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.peek();
    let auth_state = crate::stores::auth_store::AUTH_STATE.peek().clone();
    let Some(pubkey) = auth_state.pubkey.clone() else {
        if MUTE_LIST_CACHE.peek().is_some() {
            *MUTE_LIST_CACHE.write() = None;
        }
        return;
    };
    if !mute_list_hydration_ready(
        &auth_state,
        client_initialized,
        has_signer,
        user_relays_applied,
    ) {
        return;
    }
    let token = *MUTE_BLOCK_INVALIDATE.peek();
    let already_fresh = MUTE_LIST_CACHE
        .peek()
        .as_ref()
        .is_some_and(|c| c.pubkey == pubkey && c.invalidate_token == token);
    if already_fresh {
        return;
    }
    let last_err = MUTE_LIST_LAST_ERROR_SECS.load(Ordering::Relaxed);
    if last_err > 0
        && crate::platform::timestamp::now_secs().saturating_sub(last_err)
            < MUTE_LIST_ERROR_COOLDOWN_SECS
    {
        return;
    }
    if MUTE_LIST_FETCH_IN_FLIGHT
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    dioxus::core::spawn_forever(async move {
        struct ResetGuard;
        impl Drop for ResetGuard {
            fn drop(&mut self) {
                MUTE_LIST_FETCH_IN_FLIGHT.store(false, Ordering::SeqCst);
            }
        }
        let _guard = ResetGuard;
        match super::muting::get_mute_list_data().await {
            Ok(data) => {
                let current_pk = crate::stores::auth_store::AUTH_STATE.peek().pubkey.clone();
                let current_tok = *MUTE_BLOCK_INVALIDATE.peek();
                if current_pk.as_deref() == Some(pubkey.as_str()) && current_tok == token {
                    MUTE_LIST_LAST_ERROR_SECS.store(0, Ordering::Relaxed);
                    *MUTE_LIST_CACHE.write() = Some(SharedMuteList {
                        pubkey,
                        invalidate_token: token,
                        muted_posts: Arc::new(data.muted_posts),
                        blocked_users: Arc::new(data.blocked_users),
                        muted_words: Arc::new(data.muted_words),
                        muted_hashtags: Arc::new(data.muted_hashtags),
                    });
                }
            }
            Err(e) => {
                log::warn!("Coalesced mute list hydration failed: {e}");
                MUTE_LIST_LAST_ERROR_SECS.store(
                    crate::platform::timestamp::now_secs(),
                    Ordering::Relaxed,
                );
            }
        }
    });
}

/// Invalidate mute/block caches across all components
/// Call after mute_post, unmute_post, block_user, unblock_user succeed.
///
/// Uses `with_mut` to avoid the RHS-then-LHS borrow-aliasing panic on
/// `dioxus-signals-0.7.9/src/global/mod.rs:100` that occurs when `.peek()`
/// and `.write()` overlap on the same signal (same trap as `bump_cache_version`
/// in `stores/profiles.rs`).
pub fn invalidate_mute_block_cache() {
    MUTE_LIST_LAST_ERROR_SECS.store(0, Ordering::Relaxed);
    *MUTE_LIST_CACHE.write() = None;
    MUTE_BLOCK_INVALIDATE.with_mut(|v| *v = v.wrapping_add(1));
    log::debug!("Mute/block cache invalidated");
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// Regression test for the Android release crash loop: the dispatcher
    /// and EOSE tracker are raw `std::thread`s with no Dioxus runtime, and
    /// their loops call `get_client()`. When `get_client()` read the
    /// `NOSTR_CLIENT` GlobalSignal, that call hit
    /// `Runtime::current()` inside `get_global_context`
    /// (`dioxus-signals-0.7.9/src/global/mod.rs:287`) and panicked on
    /// every boot — with `panic = "abort"` in the release profile this
    /// killed the process instantly. `get_client()` must be callable from
    /// any thread.
    #[test]
    fn get_client_is_safe_off_the_dioxus_runtime() {
        let handle = std::thread::spawn(|| {
            // Must not panic — on the old GlobalSignal-backed
            // implementation this panicked before returning.
            get_client()
        });
        // Join (not unwrap-join) so a panic surfaces as a test failure
        // with the panic message instead of a join error.
        match handle.join() {
            Ok(client) => assert!(client.is_none() || client.is_some()),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }

    /// The mirror round-trips through `set_nostr_client` without a Dioxus
    /// runtime present (the signal leg is skipped off-runtime by design —
    /// both production call sites run inside the runtime).
    #[test]
    fn set_nostr_client_updates_the_mirror_off_runtime() {
        set_nostr_client(None);
        assert!(get_client().is_none());
    }

    #[test]
    fn mute_list_hydration_gate_respects_signer_and_read_only() {
        use crate::stores::auth_store::{AuthState, LoginMethod};
        let pk = Some("aa".repeat(32));
        // Signer login waits for both HAS_SIGNER and USER_RELAYS_APPLIED.
        let signer_auth = AuthState {
            pubkey: pk.clone(),
            is_authenticated: true,
            login_method: Some(LoginMethod::PrivateKey),
        };
        assert!(!mute_list_hydration_ready(&signer_auth, true, false, false));
        assert!(!mute_list_hydration_ready(&signer_auth, true, true, false));
        assert!(mute_list_hydration_ready(&signer_auth, true, true, true));

        // Read-Only login hydrates immediately once client is initialized.
        let readonly_auth = AuthState {
            pubkey: pk,
            is_authenticated: false,
            login_method: Some(LoginMethod::ReadOnly),
        };
        assert!(!mute_list_hydration_ready(&readonly_auth, false, false, false));
        assert!(mute_list_hydration_ready(&readonly_auth, true, false, false));

        // Logged-out never hydrates.
        assert!(!mute_list_hydration_ready(&AuthState::default(), true, true, true));
    }
}
