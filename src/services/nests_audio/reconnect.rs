//! Reconnection support for nest audio sessions.
//!
//! Tracks each active publisher's connection config and subscriptions so that
//! a session can be torn down and re-established (by the cliff detector, the
//! JWT refresh timer, or the network-change handler) without losing track of
//! which speaker broadcasts the listener was subscribed to.
//!
//! Reference reconnect semantics for live rooms (subscriptions
//! survive session swaps) and the reference impl's `declinedPublish`
//! persistence.
//!
//! All state is process-global and keyed by `publisher_id` (one entry per
//! concurrent nest — in practice there's only one).

use std::sync::LazyLock;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Initial backoff delay before the first reconnect retry (`1s`).
const RECONNECT_BASE_DELAY_MS: u64 = 1_000;
/// Upper bound on exponential backoff between reconnect retries (`16s`).
const RECONNECT_MAX_DELAY_MS: u64 = 16_000;
/// Total reconnect attempts (attempt 0 immediate + 7 retries: 1+2+4+8+16+16+16 = 63s >= 60s).
const RECONNECT_MAX_ATTEMPTS: u32 = 8;

/// Compute bounded exponential backoff delay in milliseconds (`1s..=16s`) for
/// reconnect `attempt` (`0` = immediate initial attempt, `1+` = retries).
fn reconnect_backoff_delay_ms(attempt: u32) -> u32 {
    if attempt == 0 {
        return 0;
    }
    let shift = (attempt - 1).min(4);
    (RECONNECT_BASE_DELAY_MS.saturating_mul(1u64 << shift)).min(RECONNECT_MAX_DELAY_MS) as u32
}

/// Connection configuration captured at join time so we can reconnect without
/// the caller having to pass everything again.
#[derive(Clone, Debug)]
pub struct NestConfig {
    pub auth_url: String,
    pub relay_url: String,
    pub namespace: String,
    pub my_pubkey: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DesiredState {
    Off,
    Listener,
    Speaker,
}

struct SessionState {
    cfg: Option<NestConfig>,
    desired: DesiredState,
    /// Monotonic generation bumped on every `track_join` / `clear`. Checked
    /// across every `.await` in `recycle()` so a recycle in flight cannot
    /// re-open the mic or reconnect after `leave_room()`.
    generation: u64,
    /// Per-publisher async mutex serializing concurrent `recycle()` calls.
    recycle_lock: Arc<tokio::sync::Mutex<()>>,
    /// Speaker pubkeys we're subscribed to. Re-issued after a reconnect.
    subs: HashSet<String>,
    /// Set to true when the user has been demoted from speaker. Prevents
    /// auto-republish on reconnect. Cleared when the host re-promotes.
    declined_publish: AtomicBool,
}

static NEXT_SESSION_GEN: AtomicU64 = AtomicU64::new(1);

impl Default for SessionState {
    fn default() -> Self {
        Self {
            cfg: None,
            desired: DesiredState::Off,
            generation: NEXT_SESSION_GEN.fetch_add(1, Ordering::SeqCst),
            recycle_lock: Arc::new(tokio::sync::Mutex::new(())),
            subs: HashSet::new(),
            declined_publish: AtomicBool::new(false),
        }
    }
}

static REGISTRY: LazyLock<Mutex<HashMap<String, SessionState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn with_state<F, R>(publisher_id: &str, f: F) -> R
where
    F: FnOnce(&mut SessionState) -> R,
{
    let mut map = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let state = map.entry(publisher_id.to_string()).or_default();
    f(state)
}

/// Record the connection config and desired state after a successful join.
/// Called by `room::join_room`.
pub fn track_join(publisher_id: &str, cfg: NestConfig, publish: bool) {
    with_state(publisher_id, |s| {
        s.cfg = Some(cfg);
        s.desired = if publish {
            DesiredState::Speaker
        } else {
            DesiredState::Listener
        };
        s.generation = NEXT_SESSION_GEN.fetch_add(1, Ordering::SeqCst);
    });
}

/// Record a subscription so it can be re-issued after a reconnect.
/// Called by `room::subscribe_to_participant`.
pub fn track_subscribe(publisher_id: &str, participant_pubkey: &str) {
    with_state(publisher_id, |s| {
        s.subs.insert(participant_pubkey.to_string());
    });
}

/// Remove a subscription from tracking.
/// Called by `room::unsubscribe_from_participant`.
pub fn track_unsubscribe(publisher_id: &str, participant_pubkey: &str) {
    with_state(publisher_id, |s| {
        s.subs.remove(participant_pubkey);
    });
}

/// Set / clear the declined-publish flag. When true, `recycle_as_speaker` will
/// refuse and fall back to listener mode. Cleared by Phase 1.4's use_effect
/// when the host re-promotes the user.
#[cfg(test)]
pub fn set_declined_publish(publisher_id: &str, value: bool) {
    with_state(publisher_id, |s| {
        s.declined_publish.store(value, Ordering::Relaxed);
    });
}

/// Snapshot of whether the user is currently in speaker mode (per the last
/// successful join). The cliff detector and JWT refresh use this to decide
/// whether to recycle as listener or speaker.
#[cfg(test)]
pub fn is_speaker(publisher_id: &str) -> bool {
    with_state(publisher_id, |s| s.desired == DesiredState::Speaker)
}

/// Snapshot the speaker pubkeys currently tracked for `publisher_id`.
pub fn tracked_subscriptions(publisher_id: &str) -> Vec<String> {
    let map = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    map.get(publisher_id)
        .map(|s| s.subs.iter().cloned().collect())
        .unwrap_or_default()
}

/// Re-subscribe to a list of speaker pubkeys after a role-swap reconnect
/// (`leave_room` + `join_room`), recording each successful subscription back
/// into both reconnect state and `NEST_ROOM.subscribed_pubkeys`.
pub async fn resubscribe_all(publisher_id: &str, pubkeys: &[String]) {
    for pk in pubkeys {
        match super::room::subscribe_to_participant(publisher_id, pk).await {
            Ok(()) => {
                crate::stores::social::nest_room_store::mark_subscribed(pk.clone());
            }
            Err(e) => {
                log::warn!("Resubscribe to participant {pk} failed: {e}");
            }
        }
    }
}

/// Remove all state for a publisher. Called by `room::leave_room`.
pub fn clear(publisher_id: &str) {
    let mut map = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(state) = map.get_mut(publisher_id) {
        state.desired = DesiredState::Off;
        state.cfg = None;
        state.generation = NEXT_SESSION_GEN.fetch_add(1, Ordering::SeqCst);
    }
    map.remove(publisher_id);
}

fn generation_is_current(publisher_id: &str, expected_gen: u64) -> bool {
    let map = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    map.get(publisher_id).is_some_and(|s| {
        s.generation == expected_gen && s.desired != DesiredState::Off && s.cfg.is_some()
    })
}

/// Tear down all active Nests UDP/WebTransport sessions when a full SOCKS5h/Tor proxy
/// is enabled mid-session so clearnet media traffic cannot continue leaking.
#[cfg(not(target_arch = "wasm32"))]
pub async fn disconnect_all_for_proxy() {
    let ids: Vec<String> = {
        let mut map = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        let keys: Vec<String> = map.keys().cloned().collect();
        for state in map.values_mut() {
            state.desired = DesiredState::Off;
            state.cfg = None;
            state.generation = NEXT_SESSION_GEN.fetch_add(1, Ordering::SeqCst);
        }
        map.clear();
        keys
    };
    for id in ids {
        let _ = super::js_disconnect(&id).await;
    }
}

/// Outcome of a proactive JWT refresh recycle, distinguishing pre-disconnect
/// authentication failures (active room stays alive untouched) from post-
/// disconnect reconnect failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProactiveRecycleOutcome {
    /// Session was cleanly refreshed (or no longer active).
    Reconnected,
    /// Signing/fetching the fresh JWT failed before disconnecting the active
    /// session, so audio continues undisturbed on the existing JWT.
    PreAuthFailed(String),
    /// The old session was disconnected and reconnecting with the fresh JWT
    /// failed across retries.
    ReconnectFailed(String),
}

pub async fn recycle(publisher_id: &str) -> Result<(), String> {
    match recycle_inner(publisher_id, false).await {
        ProactiveRecycleOutcome::Reconnected => Ok(()),
        ProactiveRecycleOutcome::PreAuthFailed(e)
        | ProactiveRecycleOutcome::ReconnectFailed(e) => Err(e),
    }
}

/// Proactive JWT refresh recycle: authenticates and signs a fresh NIP-98 JWT
/// **before** calling `js_disconnect`, so transient auth/signer/rate-limit
/// errors never tear down a live audio room 60s before expiry.
pub async fn recycle_proactive_jwt(publisher_id: &str) -> ProactiveRecycleOutcome {
    recycle_inner(publisher_id, true).await
}

async fn recycle_inner(publisher_id: &str, pre_authenticate: bool) -> ProactiveRecycleOutcome {
    if crate::platform::http::is_full_proxy_active() {
        clear(publisher_id);
        let _ = super::js_disconnect(publisher_id).await;
        return ProactiveRecycleOutcome::ReconnectFailed(
            "Nests UDP audio disabled while full Tor/SOCKS5 proxy is active".to_string(),
        );
    }
    let recycle_lock = {
        let map = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(publisher_id) {
            Some(s) if s.cfg.is_some() && s.desired != DesiredState::Off => s.recycle_lock.clone(),
            _ => return ProactiveRecycleOutcome::Reconnected,
        }
    };
    let _serial = recycle_lock.lock().await;

    let (cfg, desired, declined, subs, expected_gen) = {
        let map = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(publisher_id) {
            Some(s) if s.cfg.is_some() && s.desired != DesiredState::Off => (
                s.cfg.clone().unwrap(),
                s.desired,
                s.declined_publish.load(Ordering::Relaxed),
                s.subs.clone(),
                s.generation,
            ),
            _ => return ProactiveRecycleOutcome::Reconnected,
        }
    };

    // Decide whether to come back as listener or speaker.
    let want_publish = desired == DesiredState::Speaker && !declined;

    // For proactive JWT refresh, obtain the fresh JWT BEFORE tearing down the
    // live connection so transient auth or signer failures never kill an active room.
    let mut prefetched_jwt = if pre_authenticate {
        match super::authenticate_with_nest(&cfg.auth_url, &cfg.namespace, want_publish).await {
            Ok(jwt) => {
                if crate::platform::http::is_full_proxy_active() {
                    clear(publisher_id);
                    let _ = super::js_disconnect(publisher_id).await;
                    return ProactiveRecycleOutcome::ReconnectFailed(
                        "Nests UDP audio disabled while full Tor/SOCKS5 proxy is active"
                            .to_string(),
                    );
                }
                if !generation_is_current(publisher_id, expected_gen) {
                    return ProactiveRecycleOutcome::Reconnected;
                }
                Some(jwt)
            }
            Err(e) => return ProactiveRecycleOutcome::PreAuthFailed(e),
        }
    } else {
        None
    };

    // Tear down the old session.
    let _ = super::js_disconnect(publisher_id).await;
    if !generation_is_current(publisher_id, expected_gen) {
        return ProactiveRecycleOutcome::Reconnected;
    }

    // Re-join with bounded exponential backoff (1s..16s across >= 60s window).
    let mut last_err = String::new();
    let mut connected = false;
    for attempt in 0..RECONNECT_MAX_ATTEMPTS {
        let delay_ms = reconnect_backoff_delay_ms(attempt);
        if delay_ms > 0 {
            let mut remaining = delay_ms;
            while remaining > 0 {
                let chunk = remaining.min(1_000);
                crate::platform::timer::sleep_ms(chunk).await;
                remaining -= chunk;
                if crate::platform::http::is_full_proxy_active() {
                    clear(publisher_id);
                    let _ = super::js_disconnect(publisher_id).await;
                    return ProactiveRecycleOutcome::ReconnectFailed(
                        "Nests UDP audio disabled while full Tor/SOCKS5 proxy is active"
                            .to_string(),
                    );
                }
                if !generation_is_current(publisher_id, expected_gen) {
                    let _ = super::js_disconnect(publisher_id).await;
                    return ProactiveRecycleOutcome::Reconnected;
                }
            }
        }
        if !generation_is_current(publisher_id, expected_gen) {
            let _ = super::js_disconnect(publisher_id).await;
            return ProactiveRecycleOutcome::Reconnected;
        }
        if let Err(e) = super::js_init(publisher_id).await {
            last_err = e;
            continue;
        }
        if !generation_is_current(publisher_id, expected_gen) {
            let _ = super::js_disconnect(publisher_id).await;
            return ProactiveRecycleOutcome::Reconnected;
        }
        let jwt = match prefetched_jwt.take() {
            Some(j) => j,
            None => {
                match super::authenticate_with_nest(&cfg.auth_url, &cfg.namespace, want_publish)
                    .await
                {
                    Ok(j) => j,
                    Err(e) => {
                        last_err = e;
                        let _ = super::js_disconnect(publisher_id).await;
                        continue;
                    }
                }
            }
        };
        if !generation_is_current(publisher_id, expected_gen) {
            let _ = super::js_disconnect(publisher_id).await;
            return ProactiveRecycleOutcome::Reconnected;
        }
        match super::js_connect(
            publisher_id,
            &cfg.auth_url,
            &cfg.relay_url,
            &cfg.namespace,
            &jwt,
            &cfg.my_pubkey,
        )
        .await
        {
            Ok(()) => {
                connected = true;
                break;
            }
            Err(e) => {
                last_err = e;
                let _ = super::js_disconnect(publisher_id).await;
            }
        }
    }
    if !connected {
        return ProactiveRecycleOutcome::ReconnectFailed(if last_err.is_empty() {
            "Reconnect failed".to_string()
        } else {
            last_err
        });
    }
    if !generation_is_current(publisher_id, expected_gen) {
        let _ = super::js_disconnect(publisher_id).await;
        return ProactiveRecycleOutcome::Reconnected;
    }

    // Re-check declined_publish & generation right before opening microphone.
    let still_speaker = {
        let map = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        map.get(publisher_id).is_some_and(|s| {
            s.generation == expected_gen
                && s.desired == DesiredState::Speaker
                && !s.declined_publish.load(Ordering::Relaxed)
        })
    };
    if want_publish && still_speaker {
        if let Err(e) = super::js_publish_audio(publisher_id).await {
            return ProactiveRecycleOutcome::ReconnectFailed(e);
        }
        if !generation_is_current(publisher_id, expected_gen) {
            let _ = super::js_disconnect(publisher_id).await;
            return ProactiveRecycleOutcome::Reconnected;
        }
    }

    // Re-issue all subscriptions.
    for pk in &subs {
        if !generation_is_current(publisher_id, expected_gen) {
            let _ = super::js_disconnect(publisher_id).await;
            return ProactiveRecycleOutcome::Reconnected;
        }
        let _ = super::js_subscribe_audio(publisher_id, pk).await;
    }

    // Update desired state if we fell back from speaker to listener.
    if desired == DesiredState::Speaker && !want_publish && generation_is_current(publisher_id, expected_gen) {
        with_state(publisher_id, |s| s.desired = DesiredState::Listener);
    }

    ProactiveRecycleOutcome::Reconnected
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_track_and_clear() {
        let pid = "test-track-and-clear";
        track_subscribe(pid, "pk1");
        track_subscribe(pid, "pk2");
        let count = with_state(pid, |s| s.subs.len());
        assert_eq!(count, 2);
        clear(pid);
        let exists = with_state(pid, |s| s.cfg.is_some());
        assert!(!exists);
    }

    #[test]
    fn test_declined_publish_persists() {
        let pid = "test-declined-publish";
        set_declined_publish(pid, true);
        let v = with_state(pid, |s| s.declined_publish.load(Ordering::Relaxed));
        assert!(v);
        set_declined_publish(pid, false);
        let v = with_state(pid, |s| s.declined_publish.load(Ordering::Relaxed));
        assert!(!v);
        clear(pid);
    }

    #[test]
    fn test_desired_state_tracking() {
        let pid = "test-desired-state";
        let cfg = NestConfig {
            auth_url: "https://auth.example.com".into(),
            relay_url: "https://relay.example.com".into(),
            namespace: "nests/30312:abc:def".into(),
            my_pubkey: "aa".repeat(32),
        };
        track_join(pid, cfg, true);
        assert!(is_speaker(pid));
        track_join(pid, NestConfig {
            auth_url: "https://auth.example.com".into(),
            relay_url: "https://relay.example.com".into(),
            namespace: "nests/30312:abc:def".into(),
            my_pubkey: "aa".repeat(32),
        }, false);
        assert!(!is_speaker(pid));
        clear(pid);
    }

    #[test]
    fn test_recycle_returns_ok_when_off() {
        let pid = "test-recycle-off";
        let result = futures::executor::block_on(recycle(pid));
        assert!(result.is_ok());
    }

    #[test]
    fn test_reconnect_backoff_schedule_covers_at_least_60s_bounded_1s_to_16s() {
        let delays: Vec<u32> = (0..RECONNECT_MAX_ATTEMPTS)
            .map(reconnect_backoff_delay_ms)
            .collect();
        assert_eq!(
            delays,
            vec![0, 1_000, 2_000, 4_000, 8_000, 16_000, 16_000, 16_000]
        );
        for &d in &delays[1..] {
            assert!(
                (1_000..=16_000).contains(&d),
                "retry backoff delay {d}ms must stay within 1s..=16s"
            );
        }
        let total_window_ms: u64 = delays.iter().map(|&d| u64::from(d)).sum();
        assert!(
            total_window_ms >= 60_000,
            "total reconnect backoff window ({total_window_ms}ms) must be >= 60s"
        );
        // Very high attempt indices stay clamped at 16s without shift overflow.
        assert_eq!(reconnect_backoff_delay_ms(50), 16_000);
        assert_eq!(reconnect_backoff_delay_ms(u32::MAX), 16_000);
    }
}
