//! Interactive NIP-42 AUTH coordinator.
//!
//! Replaces silent rejection of unknown relays with a three-tier approval flow
//! safe to await inside `nostr_sdk::policy::AdmitPolicy::admit_auth` (which runs
//! on raw tokio relay-ingester threads without a Dioxus runtime):
//!
//! - **Tier 1 (auto-allow):** User's own configured relays (NIP-65, DM, outbox,
//!   trusted, favorite, search, custom indexers, local relays, joined NIP-29
//!   group relays — falling back to defaults only when the user has not
//!   published their own lists), plus per-account persisted `Always` and
//!   in-memory session `Once` approvals.
//! - **Tier 2 (auto-deny):** NIP-51 `BLOCKED_RELAYS` and per-account persisted
//!   `Never` decisions.
//! - **Tier 3 (interactive prompt):** Coalesced per normalized relay URL,
//!   broadcast over a runtime-free `tokio::sync::watch` channel to
//!   [`crate::components::RelayAuthBanner`], awaited up to
//!   [`AUTH_APPROVAL_TIMEOUT`] (60s) inside `admit_auth`, and cancelled
//!   immediately on logout/account switch. If the user approves after the
//!   timeout expires, the coordinator reconnects the relay so it re-challenges
//!   and authenticates cleanly.

use nostrblue_protocol::CompactSortExt;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, RwLock};
use std::time::Duration;

use nostr::types::url::RelayUrl;
use nostr_sdk::policy::AdmitStatus;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::platform::storage;
use crate::services::admission_policy::{
    is_blocked_relay, is_tier1_auto_approved, relay_key, relay_purpose, AuthRelayPurpose,
};
use crate::stores::relay::refusal;

/// How long `admit_auth` waits for the user to respond to a Tier 3 banner
/// before returning a rejection so the SDK relay task does not park forever.
pub const AUTH_APPROVAL_TIMEOUT: Duration = Duration::from_secs(60);

const STORAGE_KEY_PREFIX: &str = "relay_auth_decisions_v1_";

/// Persisted per-account relay AUTH policy (`Always` or `Never`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistedAuthDecision {
    Always,
    Never,
}

/// User action from the NIP-42 approval banner or settings UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayAuthDecision {
    AllowOnce,
    AllowAlways,
    DenyOnce,
    DenyAlways,
}

/// UI-facing snapshot of a relay awaiting NIP-42 AUTH approval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingAuthRequest {
    /// Canonical normalized relay key (for resolution calls).
    pub relay_key: String,
    /// Display URL (original relay URL string).
    pub relay_url: String,
    /// Number of coalesced AUTH challenges seen for this relay while pending.
    pub challenge_count: usize,
    /// True if the initial 60s `admit_auth` wait timed out (late approval will
    /// trigger a relay reconnect so the relay re-challenges).
    pub timed_out: bool,
    /// Why nostr.blue connected to this relay (surfaced in the Tier-3 banner).
    pub purpose: AuthRelayPurpose,
}

struct PendingEntry {
    relay_url: String,
    challenge_count: usize,
    first_seen_seq: u64,
    timed_out: bool,
    decision_tx: watch::Sender<Option<bool>>,
}

#[derive(Default)]
struct CoordinatorState {
    active_pubkey: Option<String>,
    persisted: HashMap<String, PersistedAuthDecision>,
    session_once: HashSet<String>,
    session_denied: HashSet<String>,
    pending: HashMap<String, PendingEntry>,
    next_seq: u64,
}

static STATE: LazyLock<RwLock<CoordinatorState>> =
    LazyLock::new(|| RwLock::new(CoordinatorState::default()));

/// Runtime-free broadcast of the ordered pending-request list for the UI banner.
static PENDING_SNAPSHOT_TX: LazyLock<watch::Sender<Vec<PendingAuthRequest>>> =
    LazyLock::new(|| watch::channel(Vec::new()).0);

/// Enabled while `RelayAuthBanner` is mounted in `Layout`. Defaults to `false`
/// so headless unit tests never block for 60s awaiting a non-existent UI.
static INTERACTIVE_MODE: AtomicBool = AtomicBool::new(false);

/// Runtime-free mirror of whether the active main `Client` has a signer
/// attached (`E6`). Defaults to `true` in unit tests so isolated coordinator
/// tests can exercise Tier-3 prompting without standing up a full `Client`.
static AUTH_AVAILABLE: AtomicBool = AtomicBool::new(cfg!(test));

/// Update whether the main `Client` currently has an active signer capable of
/// answering NIP-42 AUTH challenges.
pub fn set_auth_available(available: bool) {
    AUTH_AVAILABLE.store(available, Ordering::SeqCst);
}

/// Whether NIP-42 AUTH signing is currently available on the main `Client`.
pub fn is_auth_available() -> bool {
    AUTH_AVAILABLE.load(Ordering::SeqCst)
}

fn storage_key(pubkey_hex: &str) -> String {
    format!("{STORAGE_KEY_PREFIX}{}", pubkey_hex.to_ascii_lowercase())
}

fn build_snapshot(state: &CoordinatorState) -> Vec<PendingAuthRequest> {
    let mut entries: Vec<(u64, PendingAuthRequest)> = state
        .pending
        .iter()
        .map(|(key, entry)| {
            (
                entry.first_seen_seq,
                PendingAuthRequest {
                    relay_key: key.clone(),
                    relay_url: entry.relay_url.clone(),
                    challenge_count: entry.challenge_count,
                    timed_out: entry.timed_out,
                    purpose: relay_purpose(&entry.relay_url),
                },
            )
        })
        .collect();
    entries.sort_compact_by_key(|(seq, _)| *seq);
    entries.into_iter().map(|(_, req)| req).collect()
}

fn publish_snapshot(state: &CoordinatorState) {
    PENDING_SNAPSHOT_TX.send_replace(build_snapshot(state));
}

fn persist_map(pubkey: &str, map: &HashMap<String, PersistedAuthDecision>) {
    if pubkey.is_empty() {
        return;
    }
    let _ = storage::set(&storage_key(pubkey), map);
}

/// Enable or disable interactive Tier 3 prompting (toggled by `RelayAuthBanner`
/// mount/unmount).
pub fn set_interactive_mode(enabled: bool) {
    INTERACTIVE_MODE.store(enabled, Ordering::SeqCst);
}

/// Subscribe to updates of the pending NIP-42 AUTH prompt queue.
pub fn subscribe_pending() -> watch::Receiver<Vec<PendingAuthRequest>> {
    PENDING_SNAPSHOT_TX.subscribe()
}

/// Current snapshot of relays awaiting NIP-42 AUTH approval.
pub fn pending_requests() -> Vec<PendingAuthRequest> {
    PENDING_SNAPSHOT_TX.borrow().clone()
}

/// Load persisted per-account `Always`/`Never` decisions when signing in.
/// Cancels any stale pending prompts from a prior session.
pub fn load_for_account(pubkey_hex: &str) {
    let normalized_pk = pubkey_hex.trim().to_ascii_lowercase();
    let loaded: HashMap<String, PersistedAuthDecision> = if normalized_pk.is_empty() {
        HashMap::new()
    } else {
        storage::get::<HashMap<String, PersistedAuthDecision>>(&storage_key(&normalized_pk))
            .unwrap_or_default()
    };

    let mut state = STATE.write().unwrap_or_else(|p| p.into_inner());
    for (_, entry) in state.pending.drain() {
        entry.decision_tx.send_replace(Some(false));
    }
    state.session_once.clear();
    state.session_denied.clear();
    state.active_pubkey = (!normalized_pk.is_empty()).then_some(normalized_pk);
    state.persisted = loaded;
    publish_snapshot(&state);
}

/// Cancel all pending AUTH prompts and clear all session/account decisions on
/// logout or account switch. Pure in-memory (safe inside `account_reset`).
pub fn reset_for_logout() {
    let mut state = STATE.write().unwrap_or_else(|p| p.into_inner());
    for (_, entry) in state.pending.drain() {
        entry.decision_tx.send_replace(Some(false));
    }
    state.active_pubkey = None;
    state.persisted.clear();
    state.session_once.clear();
    state.session_denied.clear();
    publish_snapshot(&state);
}

/// Whether `relay_url` is already approved (without prompting) via persisted
/// `Always` or session `Once`. Returns `false` if persisted `Never`.
pub fn is_user_preapproved(relay_url: &RelayUrl) -> bool {
    let key = relay_key(relay_url.as_str());
    let state = STATE.read().unwrap_or_else(|p| p.into_inner());
    if state.persisted.get(&key) == Some(&PersistedAuthDecision::Never) {
        return false;
    }
    state.persisted.get(&key) == Some(&PersistedAuthDecision::Always)
        || state.session_once.contains(&key)
}

/// Whether `relay_url` is explicitly blocked via a persisted `Never` decision.
pub fn is_user_denied_always(relay_url: &RelayUrl) -> bool {
    let key = relay_key(relay_url.as_str());
    let state = STATE.read().unwrap_or_else(|p| p.into_inner());
    state.persisted.get(&key) == Some(&PersistedAuthDecision::Never)
}

/// Sorted snapshot of persisted per-account NIP-42 AUTH decisions (`Always` / `Never`).
pub fn list_persisted_decisions() -> Vec<(String, PersistedAuthDecision)> {
    let state = STATE.read().unwrap_or_else(|p| p.into_inner());
    let mut entries: Vec<(String, PersistedAuthDecision)> = state
        .persisted
        .iter()
        .map(|(k, v)| (k.clone(), *v))
        .collect();
    entries.sort_compact_by(|a, b| a.0.cmp(&b.0));
    entries
}

/// Update (or insert) a persisted NIP-42 AUTH decision for `relay_url_or_key`.
pub fn set_persisted_decision(relay_url_or_key: &str, decision: PersistedAuthDecision) {
    let key = relay_key(relay_url_or_key);
    let to_persist = {
        let mut state = STATE.write().unwrap_or_else(|p| p.into_inner());
        let approved = matches!(decision, PersistedAuthDecision::Always);
        match decision {
            PersistedAuthDecision::Always => {
                state.session_denied.remove(&key);
                state.session_once.insert(key.clone());
            }
            PersistedAuthDecision::Never => {
                state.session_once.remove(&key);
                state.session_denied.insert(key.clone());
            }
        }
        state.persisted.insert(key.clone(), decision);
        // Resolve and dismiss any matching pending banner/waiter entry (`E6`).
        if let Some(entry) = state.pending.remove(&key) {
            entry.decision_tx.send_replace(Some(approved));
            publish_snapshot(&state);
        }
        state
            .active_pubkey
            .clone()
            .map(|pk| (pk, state.persisted.clone()))
    };
    if let Some((pk, map)) = to_persist {
        persist_map(&pk, &map);
    }
}

/// Remove a persisted NIP-42 AUTH decision so the relay reverts to interactive prompting.
pub fn clear_persisted_decision(relay_url_or_key: &str) {
    let key = relay_key(relay_url_or_key);
    let to_persist = {
        let mut state = STATE.write().unwrap_or_else(|p| p.into_inner());
        state.persisted.remove(&key);
        state.session_once.remove(&key);
        state.session_denied.remove(&key);
        state
            .active_pubkey
            .clone()
            .map(|pk| (pk, state.persisted.clone()))
    };
    if let Some((pk, map)) = to_persist {
        persist_map(&pk, &map);
    }
}

/// Remove every persisted NIP-42 AUTH decision for the signed-in account.
pub fn clear_all_persisted_decisions() {
    let to_persist = {
        let mut state = STATE.write().unwrap_or_else(|p| p.into_inner());
        state.persisted.clear();
        state.session_once.clear();
        state.session_denied.clear();
        state
            .active_pubkey
            .clone()
            .map(|pk| (pk, state.persisted.clone()))
    };
    if let Some((pk, map)) = to_persist {
        persist_map(&pk, &map);
    }
}

/// Evaluate the 3-tier NIP-42 AUTH policy for `relay_url`.
///
/// Called from `NostrBlueAdmissionPolicy::admit_auth`.
pub async fn admit_auth_challenge(relay_url: &RelayUrl) -> AdmitStatus {
    admit_auth_challenge_with_timeout(relay_url, AUTH_APPROVAL_TIMEOUT).await
}

async fn admit_auth_challenge_with_timeout(
    relay_url: &RelayUrl,
    timeout: Duration,
) -> AdmitStatus {
    // Defense-in-depth (`E6`): never auto-allow or prompt when no signer is attached.
    if !is_auth_available() {
        log::debug!("Refused NIP-42 AUTH for {relay_url}: no active signer");
        return AdmitStatus::rejected("No active signer for authentication");
    }
    let key = relay_key(relay_url.as_str());

    // Tier 2: blocked relays and persisted "Never" are always denied immediately.
    if is_blocked_relay(relay_url) || is_user_denied_always(relay_url) {
        log::info!("Refused NIP-42 AUTH to blocked/denied relay {relay_url}");
        return AdmitStatus::rejected("Relay is blocked from authentication");
    }

    // Tier 1: user's own configured relays, joined group relays, or prior
    // Always/Once decision.
    if is_tier1_auto_approved(relay_url) || is_user_preapproved(relay_url) {
        refusal::mark_auth_in_flight(relay_url);
        return AdmitStatus::success();
    }

    // Observer-capable WoT search relays (e.g. wss://search.brainstorm.world/)
    // emit an unsolicited AUTH challenge immediately upon connect even though
    // every REQ passes an explicit `observer:<hex>` lens. Decline silently so
    // users never get unexpected Tier-3 banners or NIP-07/NIP-46 signing prompts
    // unless they explicitly persisted AllowAlways / AllowOnce.
    if crate::stores::relay::nip11_info::supports_wot_observer(relay_url.as_str()) {
        log::debug!(
            "Silently declining unsolicited NIP-42 AUTH on observer-capable search relay {relay_url}"
        );
        return AdmitStatus::rejected("Observer-capable search relay uses explicit observer lens");
    }

    // Check session-level dismiss/deny so we do not re-spam after dismissal.
    {
        let state = STATE.read().unwrap_or_else(|p| p.into_inner());
        if state.session_denied.contains(&key) {
            log::debug!("Skipping NIP-42 AUTH prompt for session-denied relay {relay_url}");
            return AdmitStatus::rejected("Authentication declined for this session");
        }
    }

    if !INTERACTIVE_MODE.load(Ordering::SeqCst) {
        log::info!("Refused NIP-42 AUTH to unapproved relay {relay_url}");
        return AdmitStatus::rejected("Relay is not approved for authentication");
    }

    // Tier 3: enqueue (or coalesce into existing pending entry) and await user
    // approval up to `timeout`.
    //
    // Cancellation guard MUST be declared BEFORE `rx` so that if the SDK drops
    // this future mid-await (e.g. its 15s internal auth deadline or a socket
    // reset), `rx` drops first (decrementing `decision_tx.receiver_count()`)
    // and then this guard observes 0 active waiters and marks `timed_out = true`
    // so a late user click triggers `force_reconnect_relay`.
    struct PendingAuthWaitGuard {
        key: String,
        armed: bool,
    }
    impl Drop for PendingAuthWaitGuard {
        fn drop(&mut self) {
            if !self.armed || std::thread::panicking() {
                return;
            }
            let mut state = STATE.write().unwrap_or_else(|p| p.into_inner());
            if let Some(entry) = state.pending.get_mut(&self.key)
                && entry.decision_tx.receiver_count() == 0
                && !entry.timed_out
            {
                entry.timed_out = true;
                publish_snapshot(&state);
            }
        }
    }

    let mut wait_guard = PendingAuthWaitGuard {
        key: key.clone(),
        armed: false,
    };

    let mut rx = {
        let mut state = STATE.write().unwrap_or_else(|p| p.into_inner());
        // Re-check under write lock in case a decision raced in.
        if state.persisted.get(&key) == Some(&PersistedAuthDecision::Never)
            || state.session_denied.contains(&key)
        {
            return AdmitStatus::rejected("Relay is not approved for authentication");
        }
        if state.persisted.get(&key) == Some(&PersistedAuthDecision::Always)
            || state.session_once.contains(&key)
        {
            refusal::mark_auth_in_flight(relay_url);
            return AdmitStatus::success();
        }

        let rx = if let Some(entry) = state.pending.get_mut(&key) {
            entry.challenge_count = entry.challenge_count.saturating_add(1);
            entry.timed_out = false;
            entry.decision_tx.subscribe()
        } else {
            let seq = state.next_seq;
            state.next_seq = state.next_seq.saturating_add(1);
            let (tx, rx) = watch::channel(None);
            state.pending.insert(
                key.clone(),
                PendingEntry {
                    relay_url: relay_url.to_string(),
                    challenge_count: 1,
                    first_seen_seq: seq,
                    timed_out: false,
                    decision_tx: tx,
                },
            );
            rx
        };
        publish_snapshot(&state);
        rx
    };
    wait_guard.armed = true;

    let wait_decision = async {
        loop {
            if let Some(approved) = *rx.borrow_and_update() {
                return Some(approved);
            }
            if rx.changed().await.is_err() {
                return Some(false);
            }
        }
    };

    let approved = {
        use futures::FutureExt;
        let wait_fut = wait_decision.fuse();
        let sleep_fut = crate::platform::timer::sleep_send(timeout).fuse();
        futures::pin_mut!(wait_fut, sleep_fut);
        futures::select! {
            res = wait_fut => res,
            _ = sleep_fut => None,
        }
    };
    wait_guard.armed = false;

    match approved {
        Some(true) => {
            refusal::mark_auth_in_flight(relay_url);
            AdmitStatus::success()
        }
        Some(false) => AdmitStatus::rejected("User declined relay authentication"),
        None => {
            // Drop our receiver FIRST so `receiver_count()` reflects only
            // remaining coalesced waiters (`E6`): never mark the banner
            // `timed_out = true` while a sibling waiter is still active!
            drop(rx);
            let mut state = STATE.write().unwrap_or_else(|p| p.into_inner());
            if let Some(entry) = state.pending.get_mut(&key)
                && entry.decision_tx.receiver_count() == 0
            {
                entry.timed_out = true;
                publish_snapshot(&state);
            }
            log::info!(
                "NIP-42 AUTH approval timed out for {relay_url}; banner kept open for late approval"
            );
            AdmitStatus::rejected("Relay authentication approval timed out")
        }
    }
}

/// Returns `true` when `relay_url` currently has an interactive Tier-3 NIP-42
/// approval banner pending user action.
pub fn has_pending_prompt(relay_url: &RelayUrl) -> bool {
    let key = relay_key(relay_url.as_str());
    STATE
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .pending
        .contains_key(&key)
}

/// Apply the user's decision for a pending (or previously timed-out) relay.
///
/// If approved after `admit_auth` already timed out (no active waiters left),
/// spawns a reconnect for that relay so it re-challenges and authenticates.
pub fn resolve_auth_request(key_or_url: &str, decision: RelayAuthDecision) {
    let key = relay_key(key_or_url);
    let (should_reconnect, reconnect_url, to_persist) = {
        let mut state = STATE.write().unwrap_or_else(|p| p.into_inner());
        let approved = matches!(
            decision,
            RelayAuthDecision::AllowOnce | RelayAuthDecision::AllowAlways
        );
        match decision {
            RelayAuthDecision::AllowOnce => {
                state.session_denied.remove(&key);
                state.session_once.insert(key.clone());
            }
            RelayAuthDecision::AllowAlways => {
                state.session_denied.remove(&key);
                state.session_once.insert(key.clone());
                state
                    .persisted
                    .insert(key.clone(), PersistedAuthDecision::Always);
            }
            RelayAuthDecision::DenyOnce => {
                state.session_once.remove(&key);
                state.session_denied.insert(key.clone());
            }
            RelayAuthDecision::DenyAlways => {
                state.session_once.remove(&key);
                state.session_denied.insert(key.clone());
                state
                    .persisted
                    .insert(key.clone(), PersistedAuthDecision::Never);
            }
        }

        let removed = state.pending.remove(&key);
        let (was_late, url_for_reconnect) = match removed {
            Some(entry) => {
                let had_waiters = entry.decision_tx.receiver_count() > 0 && !entry.timed_out;
                entry.decision_tx.send_replace(Some(approved));
                (!had_waiters, entry.relay_url)
            }
            None => (true, key_or_url.to_string()),
        };

        let persist_info = if matches!(
            decision,
            RelayAuthDecision::AllowAlways | RelayAuthDecision::DenyAlways
        ) {
            let resolved_pk = state.active_pubkey.clone().or_else(|| {
                if dioxus::core::Runtime::try_current().is_some() {
                    crate::stores::auth_store::get_pubkey()
                        .map(|pk| pk.trim().to_ascii_lowercase())
                        .filter(|pk| !pk.is_empty())
                } else {
                    None
                }
            });
            if state.active_pubkey.is_none() {
                state.active_pubkey = resolved_pk.clone();
            }
            resolved_pk.map(|pk| (pk, state.persisted.clone()))
        } else {
            None
        };

        publish_snapshot(&state);
        (approved && was_late, url_for_reconnect, persist_info)
    };

    if let Some((pk, map)) = to_persist {
        persist_map(&pk, &map);
    }

    if let Ok(parsed_url) = RelayUrl::parse(&reconnect_url)
        && matches!(
            decision,
            RelayAuthDecision::AllowOnce | RelayAuthDecision::AllowAlways
        )
    {
        refusal::clear_relay_refusal(&parsed_url);
        if should_reconnect {
            reconnect_relay_for_auth(parsed_url);
        }
    }
}

/// Force-rebuild `relay_url`'s pool entry so it opens a fresh socket and
/// issues a new NIP-42 `AUTH` challenge now that the user approved it.
///
/// Uses [`crate::stores::relay::connection::force_reconnect_relay`] because
/// `relay.disconnect()` permanently marks the relay `Terminated` in
/// `nostr-sdk 0.45`, making a subsequent `relay.connect()` a no-op.
fn reconnect_relay_for_auth(relay_url: RelayUrl) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    crate::platform::spawn::spawn_forever_catch_unwind("nip42_late_approval_reconnect", async move {
        let Some(client) = crate::stores::nostr_client::get_client() else {
            return;
        };
        log::info!("Force-reconnecting {relay_url} after late NIP-42 AUTH approval");
        if let Err(e) =
            crate::stores::relay::connection::force_reconnect_relay(&client, &relay_url).await
        {
            log::warn!("Failed to force-reconnect {relay_url} after late NIP-42 AUTH approval: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::admission_policy::seed_relays_for_tests;

    async fn test_lock() -> tokio::sync::MutexGuard<'static, ()> {
        static LOCK: LazyLock<tokio::sync::Mutex<()>> =
            LazyLock::new(|| tokio::sync::Mutex::new(()));
        LOCK.lock().await
    }

    fn url(s: &str) -> RelayUrl {
        RelayUrl::parse(s).unwrap()
    }

    #[tokio::test]
    async fn tier3_coalesces_prompts_and_resolves_all_waiters() {
        let _guard = test_lock().await;
        reset_for_logout();
        seed_relays_for_tests(&[], &[]);
        set_interactive_mode(true);

        let relay = url("wss://gated.example/");
        let r1 = relay.clone();
        let r2 = relay.clone();

        let h1 = tokio::spawn(async move {
            admit_auth_challenge_with_timeout(&r1, Duration::from_secs(5)).await
        });
        let h2 = tokio::spawn(async move {
            admit_auth_challenge_with_timeout(&r2, Duration::from_secs(5)).await
        });

        // Wait briefly for both tasks to enqueue and coalesce.
        let mut coalesced = false;
        for _ in 0..50 {
            let list = pending_requests();
            if list.len() == 1 && list[0].challenge_count == 2 {
                coalesced = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(coalesced, "two concurrent challenges must coalesce into one banner entry");

        resolve_auth_request("wss://gated.example", RelayAuthDecision::AllowOnce);

        assert_eq!(h1.await.unwrap(), AdmitStatus::Success);
        assert_eq!(h2.await.unwrap(), AdmitStatus::Success);
        assert!(pending_requests().is_empty());

        // Subsequent challenge in the same session auto-allows via session_once.
        assert_eq!(
            admit_auth_challenge_with_timeout(&relay, Duration::from_millis(50)).await,
            AdmitStatus::Success
        );

        reset_for_logout();
        set_interactive_mode(false);
    }

    #[tokio::test]
    async fn logout_cancels_pending_waiters_and_clears_session_once() {
        let _guard = test_lock().await;
        reset_for_logout();
        seed_relays_for_tests(&[], &[]);
        set_interactive_mode(true);

        let relay = url("wss://pending.example");
        let r1 = relay.clone();
        let h1 = tokio::spawn(async move {
            admit_auth_challenge_with_timeout(&r1, Duration::from_secs(5)).await
        });

        for _ in 0..50 {
            if !pending_requests().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(pending_requests().len(), 1);

        reset_for_logout();
        assert_ne!(h1.await.unwrap(), AdmitStatus::Success);
        assert!(pending_requests().is_empty());

        set_interactive_mode(false);
    }

    #[tokio::test]
    async fn timeout_keeps_banner_marked_timed_out_for_late_approval() {
        let _guard = test_lock().await;
        reset_for_logout();
        seed_relays_for_tests(&[], &[]);
        set_interactive_mode(true);

        let relay = url("wss://slow.example");
        let res = admit_auth_challenge_with_timeout(&relay, Duration::from_millis(30)).await;
        assert_ne!(res, AdmitStatus::Success);

        let list = pending_requests();
        assert_eq!(list.len(), 1);
        assert!(list[0].timed_out);

        reset_for_logout();
        set_interactive_mode(false);
    }

    #[tokio::test]
    async fn observer_search_relay_skips_unsolicited_auth_without_prompt() {
        let _guard = test_lock().await;
        reset_for_logout();
        seed_relays_for_tests(&[], &[]);
        set_interactive_mode(true);

        let relay = url("wss://search.brainstorm.world/");
        let res = admit_auth_challenge_with_timeout(&relay, Duration::from_secs(5)).await;
        assert_ne!(res, AdmitStatus::Success);
        assert!(
            pending_requests().is_empty(),
            "observer-capable search relay must not pop a Tier-3 banner"
        );

        // An explicit AllowOnce / AllowAlways decision still overrides the skip.
        resolve_auth_request("wss://search.brainstorm.world", RelayAuthDecision::AllowOnce);
        assert_eq!(
            admit_auth_challenge_with_timeout(&relay, Duration::from_millis(50)).await,
            AdmitStatus::Success
        );

        reset_for_logout();
        set_interactive_mode(false);
    }

    #[tokio::test]
    async fn cancelling_auth_wait_marks_pending_entry_timed_out() {
        let _guard = test_lock().await;
        reset_for_logout();
        seed_relays_for_tests(&[], &[]);
        set_interactive_mode(true);

        let relay = url("wss://cancelled.example/");
        let r = relay.clone();
        let handle = tokio::spawn(async move {
            admit_auth_challenge_with_timeout(&r, Duration::from_secs(30)).await
        });

        // Wait until the pending entry is registered.
        for _ in 0..50 {
            if !pending_requests().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(pending_requests().len(), 1);
        assert!(!pending_requests()[0].timed_out);

        // Cancel the waiting task (simulating SDK cancelling admit_auth on timeout/drop).
        handle.abort();
        let _ = handle.await;

        let list = pending_requests();
        assert_eq!(list.len(), 1);
        assert!(
            list[0].timed_out,
            "cancelled auth waiter must mark banner entry timed_out so late click reconnects"
        );

        reset_for_logout();
        set_interactive_mode(false);
    }
}
