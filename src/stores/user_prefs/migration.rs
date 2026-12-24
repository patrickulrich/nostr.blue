//! The bridge between the unified preference blobs and the legacy per-store
//! NIP-78 events.
//!
//! The unified blobs are the record. The legacy d-tags — one per store,
//! written before the blobs existed — are a migration fallback: they are
//! read, and only read, and only where a blob did not supply the data.
//! Reading them unconditionally is not harmless: three of them are no
//! longer written (the Mostro settings and the two terms acceptances), so
//! their last values are frozen, and a frozen value applied over a newer
//! unified one is then snapshotted back into the blob on the next save.
//!
//! What lives here:
//!
//! * [`load_preferences`] — the order the sources are consulted at login;
//! * [`legacy_load_failed`] / [`retry_failed_legacy_loads`] — the same rule
//!   for the relay-reconnect retry's trigger and its body;
//! * [`resolve_terms_acceptance`] — how a terms question is answered from
//!   its three sources;
//! * [`mark_load_scheduled`] / [`SettleOnExit`] / [`wait_for_slot`] — making
//!   "has the blob loaded yet?" answerable from the first moment of a
//!   session, so a route that deep-links in during boot waits for the blob
//!   instead of racing it.

use std::time::Duration;

use dioxus::prelude::*;

use crate::stores::nostr_client::wait_for_gate;
use crate::stores::ui::sidebar_store::Nip78LoadState;
use crate::stores::user_prefs::blob::UserPrefsBlob;
use crate::stores::user_prefs::load::{load_slot, SlotLoad};
#[cfg(feature = "mostro")]
use crate::stores::user_prefs::mostro_blob::MostroPrefsBlob;
use crate::stores::user_prefs::{BlobSlot, MAIN_SLOT, MOSTRO_SLOT};

/// How long a caller that needs a slot's answer — a terms check run from a
/// route — waits for the session's load to settle before it falls back to
/// the legacy record. The post-login pipeline can legitimately take ~45 s
/// on a cold start (relay connect, NIP-65 fetch, two quorum-EOSE fetches).
#[cfg_attr(not(any(feature = "cashu", feature = "mostro", test)), allow(dead_code))]
pub const SETTLE_WAIT: Duration = Duration::from_secs(60);

/// Load every preference for the signed-in account, in order of authority.
///
/// 1. The unified blobs: `nostr.blue/prefs`, then `nostr.blue/p2p` — the
///    main blob first because it may restore the Mostro identity the p2p
///    blob is encrypted with.
/// 2. Where a blob was *not* applied, that slot's legacy d-tags: the
///    settings, sidebar, reactions and notification pointer (in parallel),
///    the Mostro settings, and the encrypted AI credentials event. The AI
///    credentials are also read from their legacy event when the main blob
///    carries none — blobs written before the snapshot read the real state
///    hold the defaults — which the loader decides itself from its state.
/// 3. The Mostro terms acceptance, from whichever source has it (the
///    `/p2p` routes gate on it).
///
/// Nothing is published here. The legacy values reach a unified blob the
/// first time the user changes a setting, through the ordinary save path —
/// a publish at login would be a signing prompt (NIP-07/46/55) the user
/// did not ask for.
pub async fn load_preferences() {
    let generation = crate::stores::auth_store::session_generation();
    let main = load_slot::<UserPrefsBlob>().await;
    #[cfg(feature = "mostro")]
    let mostro = load_slot::<MostroPrefsBlob>().await;
    // A superseded pipeline leaves the fallbacks to the one replacing it.
    if !crate::stores::auth_store::session_current(generation) {
        return;
    }

    let main_confirmed_absent = matches!(main, SlotLoad::NotFound)
        && matches!(
            *MAIN_SLOT.load_state.peek(),
            Nip78LoadState::LoadedDefaults
        );
    if main_confirmed_absent {
        futures::join!(
            crate::stores::notifications::fetch_and_merge_from_nip78(),
            crate::stores::sidebar_store::load_sidebar_preferences(),
            crate::stores::reactions_store::load_preferred_reactions(),
            async {
                if let Err(e) = crate::stores::settings_store::load_settings().await {
                    log::warn!("Failed to load settings: {}", e);
                }
            },
        );
    }
    // Skips itself when the blob already supplied the credentials.
    #[cfg(feature = "ai_chat")]
    if matches!(main, SlotLoad::Applied(_)) || main_confirmed_absent {
        crate::stores::ai_provider_store::sync_provider_state_from_relays().await;
    }
    #[cfg(feature = "mostro")]
    {
        let mostro_confirmed_absent = matches!(mostro, SlotLoad::NotFound)
            && matches!(
                *MOSTRO_SLOT.load_state.peek(),
                Nip78LoadState::LoadedDefaults
            );
        if mostro_confirmed_absent
            && let Err(e) = crate::stores::ui::p2p_settings::load_legacy_settings().await
        {
            log::warn!("Failed to load P2P settings: {e}");
        }

        if let Err(e) = crate::stores::mostro::nip78::check_p2p_terms_accepted().await {
            log::warn!("Failed to check Mostro terms: {}", e);
        }
    }
}

/// The trigger of the relay-reconnect retry (the app-shell effect), under
/// the same rule as the retry itself: a legacy loader only ever ran because
/// its slot's blob was not applied, so only then is its `Failed` a load that
/// is still owed. Once the blob has been applied (the boot retry may have
/// found it in the meantime) the blob stands and a stale `Failed` is left
/// alone — as a trigger it would otherwise fire on every relay flap.
pub fn legacy_load_failed() -> bool {
    let failed = |state: &Nip78LoadState| matches!(state, Nip78LoadState::Failed(_));
    #[cfg(feature = "ai_chat")]
    let ai_failed = failed(&crate::stores::ai_provider_store::AI_PROVIDER_STATE.peek());
    #[cfg(not(feature = "ai_chat"))]
    let ai_failed = false;
    #[cfg(feature = "mostro")]
    let mostro_failed = !slot_applied(MOSTRO_SLOT)
        && failed(&crate::stores::ui::p2p_settings::MOSTRO_SETTINGS_STATE.peek());
    #[cfg(not(feature = "mostro"))]
    let mostro_failed = false;
    (!slot_applied(MAIN_SLOT)
        && (failed(&crate::stores::sidebar_store::SIDEBAR_STATE.peek())
            || failed(&crate::stores::reactions_store::REACTIONS_STATE.peek())
            || failed(&crate::stores::settings_store::SETTINGS_STATE.peek())
            || ai_failed))
        || mostro_failed
}

/// The relay-reconnect retry of the legacy loaders. Only a `Failed` loader
/// runs again, and only while its slot's blob is still not applied.
pub async fn retry_failed_legacy_loads() {
    let failed = |state: &Nip78LoadState| matches!(state, Nip78LoadState::Failed(_));
    if !slot_applied(MAIN_SLOT) {
        if failed(&crate::stores::sidebar_store::SIDEBAR_STATE.peek()) {
            crate::stores::sidebar_store::load_sidebar_preferences().await;
        }
        if failed(&crate::stores::reactions_store::REACTIONS_STATE.peek()) {
            crate::stores::reactions_store::load_preferred_reactions().await;
        }
        if failed(&crate::stores::settings_store::SETTINGS_STATE.peek()) {
            let _ = crate::stores::settings_store::load_settings().await;
        }
        #[cfg(feature = "ai_chat")]
        if failed(&crate::stores::ai_provider_store::AI_PROVIDER_STATE.peek()) {
            crate::stores::ai_provider_store::sync_provider_state_from_relays().await;
        }
    }
    #[cfg(feature = "mostro")]
    if !slot_applied(MOSTRO_SLOT)
        && failed(&crate::stores::ui::p2p_settings::MOSTRO_SETTINGS_STATE.peek())
    {
        let _ = crate::stores::ui::p2p_settings::load_legacy_settings().await;
    }
}

/// Answer a terms question for this session.
///
/// Three sources, in order of authority:
///
/// 1. **The local cache** — instant, offline, and what a device that
///    accepted on this very device has.
/// 2. **The main preference blob** — the synced record. Its load is waited
///    for, because answering before it settles is exactly how a user who
///    accepted on another device used to be prompted again.
/// 3. **The legacy standalone event** — read only when the blob did not
///    settle the question, i.e. when the acceptance predates the blob
///    carrying it. Never written again.
///
/// The legacy event can only turn acceptance *on*: once the blob says
/// accepted, the answer is accepted whether or not a standalone event
/// exists, before or after the legacy read.
#[cfg_attr(not(any(feature = "cashu", feature = "mostro", test)), allow(dead_code))]
pub async fn resolve_terms_acceptance(
    cached: bool,
    blob_says_accepted: impl Fn() -> bool,
    legacy: impl std::future::Future<Output = Result<bool, String>>,
) -> Result<bool, String> {
    if cached || blob_says_accepted() {
        return Ok(true);
    }
    wait_for_slot(MAIN_SLOT, SETTLE_WAIT, "terms acceptance: main preference blob").await;
    if blob_says_accepted() {
        return Ok(true);
    }
    let accepted = legacy.await?;
    // The blob may have settled while the legacy event was being read.
    Ok(accepted || blob_says_accepted())
}

// ─── "Has the blob loaded yet?" ─────────────────────────────────────────

/// Mark both slots as about to load. Called synchronously when a session's
/// post-login pipeline is created, so that the question has the answer *not
/// yet* from the first moment of the session. Without it a slot sits at
/// `Pending` until its load starts, several relay round-trips into the
/// pipeline, and a caller would read that as "nothing is loading" and
/// answer from an older source.
pub fn mark_load_scheduled() {
    for state in [MAIN_SLOT.load_state, MOSTRO_SLOT.load_state] {
        *state.write() = Nip78LoadState::Loading;
    }
}

/// Settles the slot states a post-login pipeline leaves at `Loading` when it
/// ends without having run their loads (an early exit — no client, no
/// pubkey). A state left at `Loading` would have every waiter time out and
/// both retry watchers poll for nothing. Only its own session's states: a
/// superseded pipeline leaves them to the pipeline that replaced it.
pub(crate) struct SettleOnExit {
    generation: u64,
}

impl SettleOnExit {
    pub(crate) fn new(generation: u64) -> Self {
        Self { generation }
    }
}

impl Drop for SettleOnExit {
    fn drop(&mut self) {
        if !crate::stores::auth_store::session_current(self.generation) {
            return;
        }
        for state in [MAIN_SLOT.load_state, MOSTRO_SLOT.load_state] {
            if state.peek().is_loading() {
                *state.write() = Nip78LoadState::Failed(
                    "the session's preference load did not run".to_string(),
                );
            }
        }
    }
}

/// Wait until a slot's load for this session has settled — it is neither
/// pending nor loading — or `timeout` elapses. Returns whether it settled.
#[cfg_attr(not(any(feature = "cashu", feature = "mostro", test)), allow(dead_code))]
pub async fn wait_for_slot(slot: BlobSlot, timeout: Duration, context: &str) -> bool {
    wait_for_gate(
        move || !matches!(*slot.load_state.peek(), Nip78LoadState::Pending | Nip78LoadState::Loading),
        timeout,
        100,
        context,
    )
    .await
}

/// Whether this session's load applied the slot's blob.
fn slot_applied(slot: BlobSlot) -> bool {
    matches!(*slot.load_state.peek(), Nip78LoadState::Loaded)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GlobalSignals belong to a Dioxus runtime; the dom owns it, so it must
    /// outlive the guard.
    fn with_runtime(f: impl FnOnce()) {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(dioxus_core::ScopeId::ROOT, f);
    }

    #[test]
    fn a_scheduled_load_is_settled_by_a_pipeline_that_never_reaches_it() {
        with_runtime(|| {
            assert!(matches!(*MAIN_SLOT.load_state.peek(), Nip78LoadState::Pending));
            mark_load_scheduled();
            assert!(MAIN_SLOT.load_state.peek().is_loading());
            assert!(MOSTRO_SLOT.load_state.peek().is_loading());

            // Without this a route waiting on the blob would wait out its
            // whole timeout for a load that is never coming.
            drop(SettleOnExit::new(crate::stores::auth_store::session_generation()));
            assert!(MAIN_SLOT.load_state.peek().is_failed());
            assert!(MOSTRO_SLOT.load_state.peek().is_failed());
        });
    }

    #[test]
    fn a_superseded_pipeline_leaves_the_states_to_its_successor() {
        with_runtime(|| {
            mark_load_scheduled();
            // A generation that is not the current one.
            let stale = crate::stores::auth_store::session_generation() + 1;
            drop(SettleOnExit::new(stale));
            assert!(MAIN_SLOT.load_state.peek().is_loading());
            assert!(MOSTRO_SLOT.load_state.peek().is_loading());
        });
    }

    /// A single-threaded tokio runtime keeps the thread-local Dioxus runtime
    /// guard valid across the awaits.
    async fn resolve(cached: bool, blob: bool, legacy: Result<bool, String>) -> Result<bool, String> {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        // A session whose load already ran and found no blob: nothing is
        // worth waiting for, so these exercise the resolution, not the wait.
        *MAIN_SLOT.load_state.write() = Nip78LoadState::LoadedDefaults;
        resolve_terms_acceptance(cached, || blob, async move { legacy }).await
    }

    /// The wait itself. Native-only: its poll sleeps through tokio.
    #[cfg(not(feature = "web"))]
    #[tokio::test]
    async fn a_waiter_is_released_as_soon_as_the_load_settles_and_at_the_timeout_otherwise() {
        let vdom = VirtualDom::new(|| rsx! { div {} });
        let runtime = vdom.runtime();
        let _rt_guard = dioxus_core::RuntimeGuard::new(runtime.clone());
        runtime.in_scope(dioxus_core::ScopeId::ROOT, mark_load_scheduled);

        // Both futures run on this thread, so the write happens under the
        // same runtime guard as the wait.
        let ((), settled) = tokio::join!(
            async {
                tokio::time::sleep(Duration::from_millis(150)).await;
                *MAIN_SLOT.load_state.write() = Nip78LoadState::Loaded;
            },
            wait_for_slot(MAIN_SLOT, Duration::from_secs(30), "test"),
        );
        assert!(settled, "the settle releases the waiter, long before the timeout");

        runtime.in_scope(dioxus_core::ScopeId::ROOT, mark_load_scheduled);
        let started = std::time::Instant::now();
        assert!(
            !wait_for_slot(MAIN_SLOT, Duration::from_millis(300), "test").await,
            "a load that never settles releases the waiter at the timeout"
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn the_cache_or_the_blob_settle_a_terms_question_without_the_legacy_event() {
        let not_read = Err("the legacy event must not be read".to_string());
        assert_eq!(resolve(true, false, not_read.clone()).await, Ok(true));
        assert_eq!(resolve(false, true, not_read).await, Ok(true));
    }

    #[tokio::test]
    async fn without_either_the_legacy_event_decides() {
        assert_eq!(resolve(false, false, Ok(true)).await, Ok(true));
        assert_eq!(resolve(false, false, Ok(false)).await, Ok(false));
        assert_eq!(
            resolve(false, false, Err("relay unreachable".to_string())).await,
            Err("relay unreachable".to_string())
        );
    }
}
