//! NIP-AC WebRTC Audio & Video Call State Machine & Signaling Store.
//!
//! Manages active call lifecycle (`Idle` -> `Offering` / `IncomingCall` ->
//! `Connecting` -> `Connected` -> `Ended` -> `Idle`), two-layer ICE candidate
//! buffering, asymmetric group mesh & renegotiation glare tie-breaking,
//! multi-device self-event deduplication, caller allowlist filtering, proxy
//! leak warnings, and ephemeral `kind:21059` Nostr signaling delivery.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use nostr::event::{Event, FinalizeEvent, FinalizeUnsignedEvent, Kind};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostrblue_platform::webrtc::{self, IceServerConfig, WebRtcBridgeEvent};
use nostrblue_protocol::CompactSortExt;
use nostrblue_protocol::nips::nip_ac::{
    self, CallSignal, CallType, IceCandidatePayload, VerifiedCallEnvelope, CONNECTING_TIMEOUT_SECS,
    RING_TIMEOUT_SECS, RING_WATCHDOG_SECS,
};

use crate::stores::ui::settings_store::{AppSettingsStoreExt, CallAllowlist, SETTINGS};

/// Maximum number of distinct `(call_id, sender_pubkey)` keys retained in Layer 1
/// pre-session ICE candidate storage.
const MAX_PRE_SESSION_ICE_KEYS: usize = 32;
/// Maximum number of buffered ICE candidates retained per key or peer.
const MAX_ICE_CANDIDATES_PER_KEY: usize = 128;
/// Bounded deduplication window for recently processed inner signaling event IDs.
const MAX_SEEN_INNER_EVENT_IDS: usize = 512;
/// Bounded history of ended/cancelled call IDs to block replay re-ringing.
const MAX_COMPLETED_CALL_IDS: usize = 128;
/// Cache TTL for resolved recipient signaling relays (`kind:10050` / `kind:10002`).
const PEER_SIGNAL_RELAYS_TTL: Duration = Duration::from_secs(300);
/// Default fallback STUN servers used only when the user has neither configured
/// custom ICE servers nor enabled `force_relay_only`.
const DEFAULT_STUN_URLS: &[&str] = &[
    "stun:stun.l.google.com:19302",
    "stun:stun.cloudflare.com:3478",
];

/// Maximum number of call history entries persisted per account.
pub const MAX_CALL_HISTORY_ENTRIES: usize = 100;

/// Direction of a completed or missed NIP-AC call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallDirection {
    Incoming,
    Outgoing,
}

/// Terminal outcome of a NIP-AC call recorded in per-account call history.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallOutcome {
    Answered,
    Missed,
    Rejected,
    Ended,
}

/// Persistent per-account call log record (`platform::storage`, capped at 100 entries).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CallHistoryEntry {
    pub call_id: String,
    pub peer_pubkey: String,
    #[serde(default)]
    pub peer_pubkeys: Vec<String>,
    pub call_type: CallType,
    pub direction: CallDirection,
    pub outcome: CallOutcome,
    pub started_at: u64,
    pub duration_secs: u64,
}

/// High-level call lifecycle phase rendered by call UI surfaces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CallPhase {
    #[default]
    Idle,
    Offering,
    IncomingCall,
    Connecting,
    Connected,
    Ended,
}

/// Per-peer WebRTC connection and media state within an active 1:1 or group call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallPeerState {
    pub pubkey: String,
    pub connection_state: String,
    pub has_remote_video: bool,
    pub is_muted: bool,
}

/// Reactive UI snapshot of the active NIP-AC call session.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActiveCallState {
    pub phase: CallPhase,
    pub call_id: Option<String>,
    pub call_type: Option<CallType>,
    pub peers: Vec<CallPeerState>,
    pub caller_pubkey: Option<String>,
    pub is_group: bool,
    pub is_muted: bool,
    pub is_video_enabled: bool,
    pub is_screen_sharing: bool,
    pub is_minimized: bool,
    pub started_at_secs: Option<u64>,
    pub connected_at_secs: Option<u64>,
    pub end_reason: Option<String>,
    pub proxy_warning_active: bool,
    pub ice_transport_relay_only: bool,
    pub selected_audio_device: Option<String>,
    pub selected_video_device: Option<String>,
    pub selected_audio_output_device: Option<String>,
    pub connection_quality: String,
}

/// Reactive state of the active NIP-AC audio/video call.
pub static ACTIVE_CALL: GlobalSignal<ActiveCallState> = Signal::global(ActiveCallState::default);

/// Unix timestamp (seconds) recorded when the NIP-AC background signaling watcher
/// activated; envelopes predating `init_timestamp - 20s` are rejected as replays.
pub static CALL_WATCHER_INIT_SECS: GlobalSignal<u64> = Signal::global(|| 0);

static CALL_ENGINE: LazyLock<Mutex<CallEngineState>> =
    LazyLock::new(|| Mutex::new(CallEngineState::default()));

type CachedPeerRelays = (universal_time::Instant, Vec<String>);

static PEER_SIGNAL_RELAYS_CACHE: LazyLock<Mutex<HashMap<PublicKey, CachedPeerRelays>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

static CALL_HISTORY_REVISION: AtomicU64 = AtomicU64::new(0);
/// Current WebAudio call tone mode: `0 = off`, `1 = incoming ringtone`, `2 = outgoing ringback`.
static ACTIVE_TONE_MODE: AtomicU8 = AtomicU8::new(0);

fn call_history_storage_key(pubkey_hex: &str) -> String {
    format!("nb_call_history_v1:{}", pubkey_hex.trim().to_ascii_lowercase())
}

fn classify_call_outcome(
    direction: CallDirection,
    was_connected: bool,
    reason: Option<&str>,
) -> CallOutcome {
    let normalized = reason.map(|r| r.trim().to_ascii_lowercase());
    if was_connected {
        return match normalized.as_deref() {
            Some("local_hangup" | "remote_hangup" | "proxy_enabled" | "peer_disconnected") => {
                CallOutcome::Ended
            }
            _ => CallOutcome::Answered,
        };
    }
    match normalized.as_deref() {
        Some("declined" | "rejected" | "busy") => CallOutcome::Rejected,
        Some("answered_elsewhere") => CallOutcome::Answered,
        Some("missed" | "timeout") => CallOutcome::Missed,
        _ => match direction {
            CallDirection::Incoming => CallOutcome::Missed,
            CallDirection::Outgoing => CallOutcome::Ended,
        },
    }
}

fn build_call_history_entry(
    local_pk: &str,
    snapshot: &ActiveCallState,
    override_reason: Option<&str>,
    ended_at_secs: u64,
) -> Option<CallHistoryEntry> {
    let call_id = snapshot.call_id.clone().filter(|id| !id.is_empty())?;
    let local_lower = local_pk.trim().to_ascii_lowercase();
    let mut peer_pubkeys: Vec<String> = snapshot
        .peers
        .iter()
        .map(|p| p.pubkey.to_ascii_lowercase())
        .filter(|pk| !pk.is_empty() && *pk != local_lower)
        .collect();
    if peer_pubkeys.is_empty()
        && let Some(ref caller) = snapshot.caller_pubkey
    {
        let c = caller.to_ascii_lowercase();
        if !c.is_empty() && c != local_lower {
            peer_pubkeys.push(c);
        }
    }
    let peer_pubkey = peer_pubkeys.first()?.clone();
    let direction = if snapshot
        .caller_pubkey
        .as_deref()
        .is_some_and(|c| c.eq_ignore_ascii_case(&local_lower))
    {
        CallDirection::Outgoing
    } else {
        CallDirection::Incoming
    };
    let started_at = snapshot.started_at_secs.unwrap_or(ended_at_secs);
    let was_connected = snapshot.connected_at_secs.is_some();
    let duration_secs = snapshot
        .connected_at_secs
        .map(|conn| ended_at_secs.saturating_sub(conn))
        .unwrap_or(0);
    let reason = override_reason.or(snapshot.end_reason.as_deref());
    let outcome = classify_call_outcome(direction, was_connected, reason);

    Some(CallHistoryEntry {
        call_id,
        peer_pubkey,
        peer_pubkeys,
        call_type: snapshot.call_type.unwrap_or(CallType::Voice),
        direction,
        outcome,
        started_at,
        duration_secs,
    })
}

fn merge_call_history_entry(
    mut entries: Vec<CallHistoryEntry>,
    entry: CallHistoryEntry,
) -> Vec<CallHistoryEntry> {
    entries.retain(|e| e.call_id != entry.call_id);
    entries.insert(0, entry);
    entries.sort_compact_by(|a, b| b.started_at.cmp(&a.started_at));
    if entries.len() > MAX_CALL_HISTORY_ENTRIES {
        entries.truncate(MAX_CALL_HISTORY_ENTRIES);
    }
    entries
}

fn persist_call_history_entry(local_pk: &str, entry: CallHistoryEntry) {
    if local_pk.trim().is_empty() {
        return;
    }
    let key = call_history_storage_key(local_pk);
    let existing: Vec<CallHistoryEntry> = nostrblue_platform::storage::get(&key).unwrap_or_default();
    let updated = merge_call_history_entry(existing, entry);
    if let Err(err) = nostrblue_platform::storage::set(&key, &updated) {
        log::debug!("Failed persisting call history entry: {err}");
    }
    CALL_HISTORY_REVISION.fetch_add(1, Ordering::Relaxed);
}

fn flush_pending_history(pending: Option<(String, CallHistoryEntry)>) {
    if let Some((local_pk, entry)) = pending {
        persist_call_history_entry(&local_pk, entry);
    }
}

/// Read persisted call history for a specific account pubkey (newest first, max 100).
pub fn get_call_history_for(pubkey_hex: &str) -> Vec<CallHistoryEntry> {
    let trimmed = pubkey_hex.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    nostrblue_platform::storage::get(&call_history_storage_key(trimmed)).unwrap_or_default()
}

/// Read persisted call history for the currently signed-in account (newest first, max 100).
pub fn get_call_history() -> Vec<CallHistoryEntry> {
    match current_local_pubkey_hex() {
        Ok(pk) => get_call_history_for(&pk),
        Err(_) => Vec::new(),
    }
}

/// Clear persisted call history for a specific account pubkey.
pub fn clear_call_history_for(pubkey_hex: &str) {
    let trimmed = pubkey_hex.trim();
    if trimmed.is_empty() {
        return;
    }
    let _ = nostrblue_platform::storage::delete(&call_history_storage_key(trimmed));
    CALL_HISTORY_REVISION.fetch_add(1, Ordering::Relaxed);
}

/// Clear persisted call history for the currently signed-in account.
pub fn clear_call_history() {
    if let Ok(pk) = current_local_pubkey_hex() {
        clear_call_history_for(&pk);
    }
}

/// Monotonic counter incremented whenever persisted call history changes.
pub fn call_history_revision() -> u64 {
    CALL_HISTORY_REVISION.load(Ordering::Relaxed)
}

/// Stop any active Web/Desktop ringtone or ringback tone immediately.
pub fn stop_ringtone_audio() {
    update_ringtone_audio_mode(0);
}

#[cfg(feature = "mobile_platform")]
fn update_ringtone_audio_mode(desired: u8) {
    ACTIVE_TONE_MODE.store(desired, Ordering::SeqCst);
}

#[cfg(not(feature = "mobile_platform"))]
fn update_ringtone_audio_mode(desired: u8) {
    let prev = ACTIVE_TONE_MODE.swap(desired, Ordering::SeqCst);
    if prev == desired {
        return;
    }
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    nostrblue_platform::spawn::spawn_forever_catch_unwind("call_tone_audio", async move {
        let script = if desired == 0 {
            r#"
            (() => {
                try {
                    if (window.__nbCallTone && typeof window.__nbCallTone.stop === 'function') {
                        window.__nbCallTone.stop();
                    }
                } catch (_e) {}
                window.__nbCallTone = null;
            })();
            "#
            .to_string()
        } else {
            let is_incoming = desired == 1;
            let cfg_json = serde_json::to_string(&serde_json::json!({
                "onMs": if is_incoming { 1200u32 } else { 1000u32 },
                "periodMs": if is_incoming { 3400u32 } else { 4000u32 },
                "gainLevel": if is_incoming { 0.08f64 } else { 0.045f64 },
                "freqA": 440.0f64,
                "freqB": if is_incoming { 554.0f64 } else { 480.0f64 },
            }))
            .unwrap_or_else(|_| "{}".to_string());
            format!(
                r#"
                ((cfg) => {{
                    try {{
                        if (window.__nbCallTone && typeof window.__nbCallTone.stop === 'function') {{
                            window.__nbCallTone.stop();
                        }}
                    }} catch (_e) {{}}
                    window.__nbCallTone = null;
                    const AudioCtx = window.AudioContext || window.webkitAudioContext;
                    if (!AudioCtx) return;
                    let ctx = null;
                    let timer = null;
                    let activeGain = null;
                    let oscA = null;
                    let oscB = null;
                    let stopped = false;

                    const stop = () => {{
                        if (stopped) return;
                        stopped = true;
                        if (timer !== null) {{
                            clearInterval(timer);
                            timer = null;
                        }}
                        try {{ if (oscA) oscA.stop(); }} catch (_e) {{}}
                        try {{ if (oscB) oscB.stop(); }} catch (_e) {{}}
                        try {{ if (oscA) oscA.disconnect(); }} catch (_e) {{}}
                        try {{ if (oscB) oscB.disconnect(); }} catch (_e) {{}}
                        try {{ if (activeGain) activeGain.disconnect(); }} catch (_e) {{}}
                        oscA = null;
                        oscB = null;
                        activeGain = null;
                        if (ctx) {{
                            try {{ ctx.close().catch(() => {{}}); }} catch (_e) {{}}
                            ctx = null;
                        }}
                    }};

                    try {{
                        ctx = new AudioCtx();
                        if (ctx.state === 'suspended') {{
                            ctx.resume().catch(() => {{}});
                        }}
                        activeGain = ctx.createGain();
                        activeGain.gain.setValueAtTime(0.0, ctx.currentTime);
                        activeGain.connect(ctx.destination);

                        oscA = ctx.createOscillator();
                        oscA.type = 'sine';
                        oscA.frequency.setValueAtTime(cfg.freqA, ctx.currentTime);
                        oscA.connect(activeGain);

                        oscB = ctx.createOscillator();
                        oscB.type = 'sine';
                        oscB.frequency.setValueAtTime(cfg.freqB, ctx.currentTime);
                        oscB.connect(activeGain);

                        oscA.start();
                        oscB.start();

                        const pulse = () => {{
                            if (stopped || !ctx || !activeGain) return;
                            if (ctx.state === 'suspended') {{
                                ctx.resume().catch(() => {{}});
                            }}
                            const now = ctx.currentTime;
                            const dur = cfg.onMs / 1000.0;
                            try {{
                                activeGain.gain.cancelScheduledValues(now);
                                activeGain.gain.setValueAtTime(0.0, now);
                                activeGain.gain.linearRampToValueAtTime(cfg.gainLevel, now + 0.025);
                                activeGain.gain.setValueAtTime(cfg.gainLevel, now + Math.max(0.05, dur - 0.03));
                                activeGain.gain.linearRampToValueAtTime(0.0, now + dur);
                            }} catch (_e) {{}}
                        }};

                        pulse();
                        timer = setInterval(pulse, cfg.periodMs);
                        window.__nbCallTone = {{ stop }};
                    }} catch (_e) {{
                        stop();
                    }}
                }})({cfg_json});
                "#
            )
        };
        let _ = document::eval(&script).await;
    });
}

// ---------------------------------------------------------------------------
// Pure Deterministic Call Engine (unit-tested without network or WebRTC I/O)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
struct IncomingContext {
    local_pk: String,
    now_secs: u64,
    allowlist: CallAllowlist,
    is_known_contact: bool,
    is_following: bool,
    force_relay_only: bool,
    proxy_warning_active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum EngineAction {
    SendSignal {
        to_peers: Vec<String>,
        all_recipients: Vec<String>,
        signal: CallSignal,
    },
    AcceptMeshOfferAndAnswer {
        call_id: String,
        peer_pubkey: String,
        remote_sdp: String,
    },
    InitiateMeshOffer {
        call_id: String,
        call_type: CallType,
        peer_pubkey: String,
        all_recipients: Vec<String>,
        group_id: Option<String>,
    },
    ApplyRemoteAnswer {
        call_id: String,
        peer_pubkey: String,
        remote_sdp: String,
    },
    AddRemoteIceCandidate {
        peer_pubkey: String,
        candidate: IceCandidatePayload,
    },
    RollbackLocalDescription {
        peer_pubkey: String,
    },
    ApplyRenegotiate {
        call_id: String,
        peer_pubkey: String,
        remote_sdp: String,
        sdp_type: String,
        polite: bool,
    },
    ClosePeer {
        peer_pubkey: String,
    },
    TeardownAll,
    NotifyNativeRinging {
        call_id: String,
        caller_pubkey: String,
        is_video: bool,
    },
    NotifyNativeConnected {
        call_id: String,
        peer_pubkey: String,
        is_video: bool,
    },
    NotifyNativeEnded,
    SpawnRingTimers {
        session_gen: u64,
        call_id: String,
    },
    SpawnConnectingTimer {
        session_gen: u64,
        call_id: String,
    },
    ScheduleEndedCleanup {
        session_gen: u64,
    },
}

struct OutgoingCallParams {
    call_id: String,
    local_pk: String,
    peer_pubkeys: Vec<String>,
    call_type: CallType,
    now_secs: u64,
    force_relay_only: bool,
    proxy_warning_active: bool,
}

#[derive(Debug, Default)]
struct CallEngineState {
    state: ActiveCallState,
    session_gen: u64,
    pending_incoming_offer_sdp: Option<String>,
    pending_incoming_participants: Vec<String>,
    pending_mesh_offers: HashMap<String, String>,
    group_id: Option<String>,
    /// Layer 1 ICE buffer keyed by `(call_id, sender_pubkey)` — captures candidates
    /// arriving before session start or while ringing; NEVER cleared on accept.
    pre_session_ice: HashMap<(String, String), Vec<IceCandidatePayload>>,
    pre_session_ice_order: VecDeque<(String, String)>,
    /// Layer 2 ICE buffer keyed by `peer_pubkey` for the active call while that
    /// peer's remote SDP description has not yet been applied.
    peer_pending_ice: HashMap<String, Vec<IceCandidatePayload>>,
    /// Peers whose remote SDP description has been applied to their PeerConnection.
    remote_desc_set: HashSet<String>,
    /// Peers toward whom we currently have an in-flight outgoing renegotiation offer.
    making_offer: HashSet<String>,
    seen_inner_event_ids: VecDeque<String>,
    seen_inner_event_set: HashSet<String>,
    completed_call_ids: VecDeque<String>,
    completed_call_set: HashSet<String>,
    bridge_pump_gen: u64,
    native_action_pump_gen: u64,
    local_pk: Option<String>,
    pending_history: Option<(String, CallHistoryEntry)>,
}

impl CallEngineState {
    fn reset(&mut self) {
        self.session_gen = self.session_gen.wrapping_add(1);
        self.state = ActiveCallState::default();
        self.pending_incoming_offer_sdp = None;
        self.pending_incoming_participants.clear();
        self.pending_mesh_offers.clear();
        self.group_id = None;
        self.pre_session_ice.clear();
        self.pre_session_ice_order.clear();
        self.peer_pending_ice.clear();
        self.remote_desc_set.clear();
        self.making_offer.clear();
        self.seen_inner_event_ids.clear();
        self.seen_inner_event_set.clear();
        self.completed_call_ids.clear();
        self.completed_call_set.clear();
        self.bridge_pump_gen = 0;
        self.native_action_pump_gen = 0;
        self.local_pk = None;
        self.pending_history = None;
    }

    fn capture_history_before_end(&mut self, override_reason: Option<&str>, ended_at_secs: u64) {
        let Some(ref local_pk) = self.local_pk else {
            return;
        };
        if let Some(entry) =
            build_call_history_entry(local_pk, &self.state, override_reason, ended_at_secs)
        {
            self.pending_history = Some((local_pk.clone(), entry));
        }
    }

    fn take_pending_history(&mut self) -> Option<(String, CallHistoryEntry)> {
        self.pending_history.take()
    }

    fn clear_active_session_fields(&mut self) {
        self.pending_incoming_offer_sdp = None;
        self.pending_incoming_participants.clear();
        self.pending_mesh_offers.clear();
        self.group_id = None;
        self.peer_pending_ice.clear();
        self.remote_desc_set.clear();
        self.making_offer.clear();
    }

    fn clear_to_idle(&mut self) {
        self.clear_active_session_fields();
        let audio = self.state.selected_audio_device.clone();
        let video = self.state.selected_video_device.clone();
        let audio_out = self.state.selected_audio_output_device.clone();
        self.state = ActiveCallState {
            selected_audio_device: audio,
            selected_video_device: video,
            selected_audio_output_device: audio_out,
            ..ActiveCallState::default()
        };
    }

    fn is_authorized_peer(&self, peer_pk: &str) -> bool {
        !matches!(self.state.phase, CallPhase::Idle | CallPhase::Ended)
            && self.state.peers.iter().any(|p| p.pubkey == peer_pk)
    }

    fn dismiss_ended(&mut self) -> bool {
        if self.state.phase == CallPhase::Ended {
            self.session_gen = self.session_gen.wrapping_add(1);
            self.clear_to_idle();
            true
        } else {
            false
        }
    }

    fn abort_if_generation(
        &mut self,
        expected_gen: u64,
        reason: &str,
    ) -> Option<(ActiveCallState, Vec<EngineAction>, u64)> {
        if self.session_gen != expected_gen
            || matches!(self.state.phase, CallPhase::Idle | CallPhase::Ended)
        {
            return None;
        }
        let mut actions = Vec::new();
        self.transition_to_ended(Some(reason.to_string()), &mut actions);
        Some((self.state.clone(), actions, self.session_gen))
    }

    fn record_seen_event(&mut self, event_id: &str) -> bool {
        if self.seen_inner_event_set.contains(event_id) {
            return false;
        }
        if self.seen_inner_event_ids.len() >= MAX_SEEN_INNER_EVENT_IDS
            && let Some(evicted) = self.seen_inner_event_ids.pop_front()
        {
            self.seen_inner_event_set.remove(&evicted);
        }
        let owned = event_id.to_string();
        self.seen_inner_event_ids.push_back(owned.clone());
        self.seen_inner_event_set.insert(owned);
        true
    }

    fn mark_call_completed(&mut self, call_id: &str) {
        if call_id.is_empty() || self.completed_call_set.contains(call_id) {
            return;
        }
        if self.completed_call_ids.len() >= MAX_COMPLETED_CALL_IDS
            && let Some(evicted) = self.completed_call_ids.pop_front()
        {
            self.completed_call_set.remove(&evicted);
        }
        let owned = call_id.to_string();
        self.completed_call_ids.push_back(owned.clone());
        self.completed_call_set.insert(owned);
    }

    fn buffer_pre_session_ice(
        &mut self,
        call_id: &str,
        sender_pk: &str,
        candidate: IceCandidatePayload,
    ) {
        let key = (call_id.to_string(), sender_pk.to_string());
        if !self.pre_session_ice.contains_key(&key) {
            if self.pre_session_ice_order.len() >= MAX_PRE_SESSION_ICE_KEYS
                && let Some(oldest) = self.pre_session_ice_order.pop_front()
            {
                self.pre_session_ice.remove(&oldest);
            }
            self.pre_session_ice_order.push_back(key.clone());
        }
        let bucket = self.pre_session_ice.entry(key).or_default();
        if bucket.len() < MAX_ICE_CANDIDATES_PER_KEY {
            bucket.push(candidate);
        }
    }

    fn buffer_peer_pending_ice(&mut self, peer_pk: &str, candidate: IceCandidatePayload) {
        let bucket = self
            .peer_pending_ice
            .entry(peer_pk.to_string())
            .or_default();
        if bucket.len() < MAX_ICE_CANDIDATES_PER_KEY {
            bucket.push(candidate);
        }
    }

    fn move_pre_session_ice_to_peer_pending(&mut self, call_id: &str, peer_pk: &str) {
        let key = (call_id.to_string(), peer_pk.to_string());
        if let Some(early) = self.pre_session_ice.remove(&key) {
            self.pre_session_ice_order.retain(|k| k != &key);
            let pending = self.peer_pending_ice.entry(peer_pk.to_string()).or_default();
            // Preserve chronological order: Layer 1 pre-session candidates precede any Layer 2 arrivals.
            let mut combined = early;
            combined.append(pending);
            combined.truncate(MAX_ICE_CANDIDATES_PER_KEY);
            *pending = combined;
        }
    }

    fn mark_remote_desc_set_and_drain_ice(
        &mut self,
        call_id: &str,
        peer_pk: &str,
    ) -> Vec<IceCandidatePayload> {
        self.remote_desc_set.insert(peer_pk.to_string());
        let mut drained = Vec::new();
        let key = (call_id.to_string(), peer_pk.to_string());
        if let Some(early) = self.pre_session_ice.remove(&key) {
            self.pre_session_ice_order.retain(|k| k != &key);
            drained.extend(early);
        }
        if let Some(pending) = self.peer_pending_ice.remove(peer_pk) {
            drained.extend(pending);
        }
        drained.truncate(MAX_ICE_CANDIDATES_PER_KEY);
        drained
    }

    fn ensure_peer(&mut self, peer_pk: &str, initial_state: &str) {
        if !self.state.peers.iter().any(|p| p.pubkey == peer_pk) {
            self.state.peers.push(CallPeerState {
                pubkey: peer_pk.to_string(),
                connection_state: initial_state.to_string(),
                has_remote_video: false,
                is_muted: false,
            });
            if self.state.peers.len() > 1 {
                self.state.is_group = true;
            }
        }
    }

    fn begin_outgoing(&mut self, params: OutgoingCallParams) -> Result<u64, String> {
        let OutgoingCallParams {
            call_id,
            local_pk,
            peer_pubkeys,
            call_type,
            now_secs,
            force_relay_only,
            proxy_warning_active,
        } = params;
        if !matches!(self.state.phase, CallPhase::Idle | CallPhase::Ended) {
            return Err("A call is already in progress".to_string());
        }
        self.clear_active_session_fields();
        self.local_pk = Some(local_pk.to_ascii_lowercase());
        self.session_gen = self.session_gen.wrapping_add(1);
        let is_group = peer_pubkeys.len() > 1;
        if is_group {
            self.group_id = Some(call_id.clone());
        }
        let audio = self.state.selected_audio_device.clone();
        let video = self.state.selected_video_device.clone();
        let audio_out = self.state.selected_audio_output_device.clone();
        self.state = ActiveCallState {
            phase: CallPhase::Offering,
            call_id: Some(call_id),
            call_type: Some(call_type),
            peers: peer_pubkeys
                .into_iter()
                .map(|pubkey| CallPeerState {
                    pubkey,
                    connection_state: "offering".to_string(),
                    has_remote_video: false,
                    is_muted: false,
                })
                .collect(),
            caller_pubkey: Some(local_pk),
            is_group,
            is_muted: false,
            is_video_enabled: call_type == CallType::Video,
            is_screen_sharing: false,
            is_minimized: false,
            started_at_secs: Some(now_secs),
            connected_at_secs: None,
            end_reason: None,
            proxy_warning_active,
            ice_transport_relay_only: force_relay_only,
            selected_audio_device: audio,
            selected_video_device: video,
            selected_audio_output_device: audio_out,
            connection_quality: String::new(),
        };
        Ok(self.session_gen)
    }

    fn allowlist_permits(ctx: &IncomingContext) -> bool {
        match ctx.allowlist {
            CallAllowlist::FollowingOnly => ctx.is_following,
            CallAllowlist::KnownContacts => ctx.is_following || ctx.is_known_contact,
            CallAllowlist::Everyone => true,
        }
    }

    fn transition_to_ended(&mut self, reason: Option<String>, actions: &mut Vec<EngineAction>) {
        let ended_at = nostrblue_platform::timestamp::now_secs().max(
            self.state
                .connected_at_secs
                .or(self.state.started_at_secs)
                .unwrap_or(0),
        );
        self.capture_history_before_end(reason.as_deref(), ended_at);
        if let Some(cid) = self.state.call_id.clone() {
            self.mark_call_completed(&cid);
        }
        self.session_gen = self.session_gen.wrapping_add(1);
        self.clear_active_session_fields();
        self.state.phase = CallPhase::Ended;
        self.state.end_reason = reason;
        self.state.is_screen_sharing = false;
        actions.push(EngineAction::TeardownAll);
        actions.push(EngineAction::NotifyNativeEnded);
        actions.push(EngineAction::ScheduleEndedCleanup {
            session_gen: self.session_gen,
        });
    }

    fn on_incoming_envelope(
        &mut self,
        envelope: VerifiedCallEnvelope,
        ctx: &IncomingContext,
    ) -> Vec<EngineAction> {
        let mut actions = Vec::new();
        if !self.record_seen_event(&envelope.inner_event_id) {
            return actions;
        }

        let sender_pk = envelope.sender_pubkey.to_ascii_lowercase();
        let local_pk = ctx.local_pk.to_ascii_lowercase();
        if !local_pk.is_empty() {
            self.local_pk = Some(local_pk.clone());
        }
        let is_self = !local_pk.is_empty() && sender_pk == local_pk;

        // P0-21: Defense-in-depth recipient binding on the inner envelope `p` tags
        // (self-copies signed by `local_pk` are allowed even if another device omitted
        // `local_pk` from the inner `p` tags).
        if !is_self
            && !local_pk.is_empty()
            && !envelope
                .recipient_pubkeys
                .iter()
                .any(|pk| pk.eq_ignore_ascii_case(&local_pk))
        {
            return actions;
        }

        // Multi-device self-event handling:
        // - Drop self-ICE (25052) and self-Hangup (25053) unconditionally.
        // - Do NOT drop self-Answer (25051) or self-Reject (25054) at ingress:
        //   when ringing on this device for the same call_id, cancel ringing locally
        //   and mark the call_id completed so stale retransmissions never re-ring.
        if is_self {
            match &envelope.signal {
                CallSignal::IceCandidate { .. } | CallSignal::Hangup { .. } => {
                    return actions;
                }
                CallSignal::Answer { call_id, .. } | CallSignal::Reject { call_id, .. } => {
                    if self.state.phase == CallPhase::IncomingCall
                        && self.state.call_id.as_deref() == Some(call_id.as_str())
                    {
                        let self_reason = if matches!(&envelope.signal, CallSignal::Answer { .. }) {
                            "answered_elsewhere"
                        } else {
                            "rejected"
                        };
                        self.capture_history_before_end(Some(self_reason), ctx.now_secs);
                        self.mark_call_completed(call_id);
                        self.session_gen = self.session_gen.wrapping_add(1);
                        self.clear_to_idle();
                        actions.push(EngineAction::NotifyNativeEnded);
                    }
                    return actions;
                }
                CallSignal::Offer { .. } | CallSignal::Renegotiate { .. } => {
                    return actions;
                }
            }
        }

        if self.completed_call_set.contains(envelope.signal.call_id()) {
            return actions;
        }

        match envelope.signal {
            CallSignal::Offer {
                call_id,
                call_type,
                sdp,
                recipients,
                group_id,
            } => {
                let active_call_id = self.state.call_id.as_deref();
                let is_same_active_call = active_call_id == Some(call_id.as_str())
                    && !matches!(self.state.phase, CallPhase::Idle | CallPhase::Ended);

                // P0-21: Same active call_id: ONLY already-authorized participants of
                // the active call may send mesh offers or introduce newly invited peers.
                if is_same_active_call {
                    if !self.is_authorized_peer(&sender_pk) {
                        return actions;
                    }
                    match self.state.phase {
                        CallPhase::IncomingCall => {
                            if !self.state.is_group {
                                return actions;
                            }
                            // Another authorized group peer already sent us an offer while
                            // we are still ringing; queue it to answer immediately on accept.
                            self.pending_mesh_offers.insert(sender_pk.clone(), sdp);
                            if !self.pending_incoming_participants.contains(&sender_pk) {
                                self.pending_incoming_participants.push(sender_pk);
                            }
                            return actions;
                        }
                        CallPhase::Offering | CallPhase::Connecting | CallPhase::Connected => {
                            if !self.state.is_group && group_id.is_none() && recipients.len() <= 1 {
                                return actions;
                            }
                            self.move_pre_session_ice_to_peer_pending(&call_id, &sender_pk);
                            actions.push(EngineAction::AcceptMeshOfferAndAnswer {
                                call_id: call_id.clone(),
                                peer_pubkey: sender_pk.clone(),
                                remote_sdp: sdp,
                            });
                            // Mid-call invitee expansion: only an authorized participant
                            // who also passes the caller allowlist may expand the mesh.
                            if self.state.phase == CallPhase::Connected
                                && Self::allowlist_permits(ctx)
                            {
                                let new_peers: Vec<String> = recipients
                                    .iter()
                                    .map(|r| r.to_ascii_lowercase())
                                    .filter(|pk| {
                                        *pk != local_pk
                                            && *pk != sender_pk
                                            && !self.state.peers.iter().any(|p| p.pubkey == *pk)
                                    })
                                    .collect();
                                actions.extend(self.invite_peers_from_connected(
                                    &local_pk,
                                    &new_peers,
                                ));
                            }
                            return actions;
                        }
                        CallPhase::Idle | CallPhase::Ended => {}
                    }
                }

                // W2-P1-01: Enforce caller allowlist BEFORE busy-rejecting a different
                // call_id (except for peers already authorized in the active call) so
                // disallowed strangers receive identical silence whether idle or in a call.
                if !Self::allowlist_permits(ctx) && !self.is_authorized_peer(&sender_pk) {
                    return actions;
                }

                let is_busy_other_call = matches!(
                    self.state.phase,
                    CallPhase::Offering
                        | CallPhase::IncomingCall
                        | CallPhase::Connecting
                        | CallPhase::Connected
                ) && active_call_id != Some(call_id.as_str());

                if is_busy_other_call {
                    actions.push(EngineAction::SendSignal {
                        to_peers: vec![sender_pk.clone()],
                        all_recipients: vec![sender_pk],
                        signal: CallSignal::Reject {
                            call_id,
                            reason: Some("busy".to_string()),
                        },
                    });
                    return actions;
                }

                // New incoming call while Idle (or Ended cooldown): caller already
                // passed allowlist above (and `is_authorized_peer` is always false when
                // Idle/Ended).
                self.clear_active_session_fields();
                self.session_gen = self.session_gen.wrapping_add(1);

                let mut participants: Vec<String> = vec![sender_pk.clone()];
                for rcpt in recipients {
                    let norm = rcpt.to_ascii_lowercase();
                    if norm != local_pk && !participants.contains(&norm) {
                        participants.push(norm);
                    }
                }
                let is_group = participants.len() > 1 || group_id.is_some();
                let audio = self.state.selected_audio_device.clone();
                let video = self.state.selected_video_device.clone();
                let audio_out = self.state.selected_audio_output_device.clone();
                self.state = ActiveCallState {
                    phase: CallPhase::IncomingCall,
                    call_id: Some(call_id.clone()),
                    call_type: Some(call_type),
                    peers: participants
                        .iter()
                        .map(|pk| CallPeerState {
                            pubkey: pk.clone(),
                            connection_state: "ringing".to_string(),
                            has_remote_video: false,
                            is_muted: false,
                        })
                        .collect(),
                    caller_pubkey: Some(sender_pk.clone()),
                    is_group,
                    is_muted: false,
                    is_video_enabled: call_type == CallType::Video,
                    is_screen_sharing: false,
                    is_minimized: false,
                    started_at_secs: Some(ctx.now_secs),
                    connected_at_secs: None,
                    end_reason: None,
                    proxy_warning_active: ctx.proxy_warning_active,
                    ice_transport_relay_only: ctx.force_relay_only,
                    selected_audio_device: audio,
                    selected_video_device: video,
                    selected_audio_output_device: audio_out,
                    connection_quality: String::new(),
                };
                self.pending_incoming_offer_sdp = Some(sdp);
                self.pending_incoming_participants = participants;
                self.group_id = group_id;

                actions.push(EngineAction::NotifyNativeRinging {
                    call_id: call_id.clone(),
                    caller_pubkey: sender_pk,
                    is_video: call_type == CallType::Video,
                });
                actions.push(EngineAction::SpawnRingTimers {
                    session_gen: self.session_gen,
                    call_id,
                });
            }

            CallSignal::Answer { call_id, sdp } => {
                if self.state.call_id.as_deref() != Some(call_id.as_str())
                    || !matches!(
                        self.state.phase,
                        CallPhase::Offering | CallPhase::Connecting | CallPhase::Connected
                    )
                    || !self.is_authorized_peer(&sender_pk)
                {
                    return actions;
                }
                // Canonical NIP-AC renegotiation answers arrive as kind:25051 (`Answer`):
                // clear `making_offer` for this peer without regressing a `"connected"`
                // peer back to `"connecting"`.
                self.making_offer.remove(&sender_pk);
                if self.state.phase == CallPhase::Offering {
                    self.state.phase = CallPhase::Connecting;
                    actions.push(EngineAction::SpawnConnectingTimer {
                        session_gen: self.session_gen,
                        call_id: call_id.clone(),
                    });
                }
                if let Some(peer) = self.state.peers.iter_mut().find(|p| p.pubkey == sender_pk)
                    && peer.connection_state != "connected"
                {
                    peer.connection_state = "connecting".to_string();
                }
                self.move_pre_session_ice_to_peer_pending(&call_id, &sender_pk);
                actions.push(EngineAction::ApplyRemoteAnswer {
                    call_id,
                    peer_pubkey: sender_pk,
                    remote_sdp: sdp,
                });
            }

            CallSignal::IceCandidate { call_id, candidate } => {
                let is_matching_call = self.state.call_id.as_deref() == Some(call_id.as_str())
                    && !matches!(self.state.phase, CallPhase::Idle | CallPhase::Ended);
                if is_matching_call {
                    if !self.is_authorized_peer(&sender_pk) {
                        return actions;
                    }
                    if self.state.phase == CallPhase::IncomingCall {
                        // Layer 1: ringing call buffer for authorized participants.
                        self.buffer_pre_session_ice(&call_id, &sender_pk, candidate);
                    } else if !self.remote_desc_set.contains(&sender_pk) {
                        // Layer 2: active session buffer awaiting remote SDP description.
                        self.buffer_peer_pending_ice(&sender_pk, candidate);
                    } else {
                        actions.push(EngineAction::AddRemoteIceCandidate {
                            peer_pubkey: sender_pk,
                            candidate,
                        });
                    }
                } else if Self::allowlist_permits(ctx) {
                    // Layer 1: pre-session buffer before initial Offer arrives (bounded).
                    self.buffer_pre_session_ice(&call_id, &sender_pk, candidate);
                }
            }

            CallSignal::Hangup { call_id, reason } => {
                if self.state.call_id.as_deref() != Some(call_id.as_str())
                    || !self.is_authorized_peer(&sender_pk)
                {
                    return actions;
                }
                self.handle_remote_peer_departure(
                    &sender_pk,
                    reason.or_else(|| Some("remote_hangup".to_string())),
                    &mut actions,
                );
            }

            CallSignal::Reject { call_id, reason } => {
                if self.state.call_id.as_deref() != Some(call_id.as_str())
                    || !self.is_authorized_peer(&sender_pk)
                {
                    return actions;
                }
                self.handle_remote_peer_departure(
                    &sender_pk,
                    reason.or_else(|| Some("rejected".to_string())),
                    &mut actions,
                );
            }

            CallSignal::Renegotiate {
                call_id,
                sdp,
                sdp_type,
            } => {
                if self.state.call_id.as_deref() != Some(call_id.as_str())
                    || !matches!(self.state.phase, CallPhase::Connecting | CallPhase::Connected)
                    || !self.is_authorized_peer(&sender_pk)
                {
                    return actions;
                }
                if sdp_type == "offer" {
                    let polite = !nip_ac::wins_renegotiation_glare(&local_pk, &sender_pk);
                    if self.making_offer.contains(&sender_pk) {
                        // Mid-call 25055 glare: HIGHER pubkey wins; lower rolls back!
                        if !polite {
                            return actions;
                        }
                        self.making_offer.remove(&sender_pk);
                        actions.push(EngineAction::RollbackLocalDescription {
                            peer_pubkey: sender_pk.clone(),
                        });
                    }
                    actions.push(EngineAction::ApplyRenegotiate {
                        call_id,
                        peer_pubkey: sender_pk,
                        remote_sdp: sdp,
                        sdp_type,
                        polite,
                    });
                } else if sdp_type == "answer" {
                    // Backward-compatible receive path for kind:25055 answers.
                    self.making_offer.remove(&sender_pk);
                    actions.push(EngineAction::ApplyRenegotiate {
                        call_id,
                        peer_pubkey: sender_pk,
                        remote_sdp: sdp,
                        sdp_type,
                        polite: true,
                    });
                }
            }
        }

        actions
    }

    fn handle_remote_peer_departure(
        &mut self,
        peer_pk: &str,
        reason: Option<String>,
        actions: &mut Vec<EngineAction>,
    ) {
        if !self.is_authorized_peer(peer_pk) {
            return;
        }
        self.remote_desc_set.remove(peer_pk);
        self.making_offer.remove(peer_pk);
        self.peer_pending_ice.remove(peer_pk);
        self.pending_mesh_offers.remove(peer_pk);

        if !self.state.is_group || self.state.peers.len() <= 1 {
            self.transition_to_ended(reason, actions);
            return;
        }
        self.state.peers.retain(|p| p.pubkey != peer_pk);
        if self.state.peers.is_empty() {
            self.transition_to_ended(reason, actions);
        } else {
            actions.push(EngineAction::ClosePeer {
                peer_pubkey: peer_pk.to_string(),
            });
        }
    }

    /// Transition an `IncomingCall` to `Connecting` without clearing Layer 1
    /// `pre_session_ice`, returning caller offer info, queued peer mesh offers
    /// (for mid-call invitee expansion), and initial callee-to-callee mesh peers
    /// where `local_pk < peer_pk`.
    fn prepare_accept_incoming(&mut self, local_pk: &str) -> Result<AcceptPlan, String> {
        if self.state.phase != CallPhase::IncomingCall {
            return Err("No incoming call to accept".to_string());
        }
        let call_id = self
            .state
            .call_id
            .clone()
            .ok_or_else(|| "Incoming call missing call_id".to_string())?;
        let call_type = self.state.call_type.unwrap_or(CallType::Voice);
        let caller_pubkey = self
            .state
            .caller_pubkey
            .clone()
            .ok_or_else(|| "Incoming call missing caller pubkey".to_string())?;
        let offer_sdp = self
            .pending_incoming_offer_sdp
            .take()
            .ok_or_else(|| "Incoming call missing SDP offer".to_string())?;

        // Move Layer 1 pre-session ICE for the caller into Layer 2 (do NOT clear Layer 1
        // globally so other group peers' pre-session ICE candidates remain preserved!).
        self.move_pre_session_ice_to_peer_pending(&call_id, &caller_pubkey);

        let pending_mesh_offers: Vec<(String, String)> =
            self.pending_mesh_offers.drain().collect();
        let already_offered_peers: HashSet<String> = pending_mesh_offers
            .iter()
            .map(|(pk, _)| pk.clone())
            .collect();

        let local_lc = local_pk.to_ascii_lowercase();
        let mut initial_mesh_targets = Vec::new();
        for peer in &self.pending_incoming_participants {
            let peer_lc = peer.to_ascii_lowercase();
            if peer_lc == caller_pubkey
                || peer_lc == local_lc
                || already_offered_peers.contains(&peer_lc)
            {
                continue;
            }
            // Initial callee-to-callee mesh: LOWER pubkey initiates!
            if nip_ac::should_initiate_initial_mesh(&local_lc, &peer_lc) {
                initial_mesh_targets.push(peer_lc);
            }
        }

        let all_recipients = self.pending_incoming_participants.clone();
        let group_id = self.group_id.clone();

        self.state.phase = CallPhase::Connecting;
        if let Some(caller_peer) = self
            .state
            .peers
            .iter_mut()
            .find(|p| p.pubkey == caller_pubkey)
        {
            caller_peer.connection_state = "connecting".to_string();
        }
        for (mesh_peer, _) in &pending_mesh_offers {
            self.move_pre_session_ice_to_peer_pending(&call_id, mesh_peer);
        }

        Ok(AcceptPlan {
            session_gen: self.session_gen,
            call_id,
            call_type,
            caller_pubkey,
            offer_sdp,
            pending_mesh_offers,
            initial_mesh_targets,
            all_recipients,
            group_id,
            force_relay_only: self.state.ice_transport_relay_only,
            selected_audio_device: self.state.selected_audio_device.clone(),
            selected_video_device: self.state.selected_video_device.clone(),
        })
    }

    /// Mid-call invitee expansion: existing `Connected` callees initiate offers
    /// toward newly invited peers regardless of pubkey ordering; the invitee
    /// remains passive and answers.
    fn invite_peers_from_connected(
        &mut self,
        local_pk: &str,
        new_peers: &[String],
    ) -> Vec<EngineAction> {
        let mut actions = Vec::new();
        if self.state.phase != CallPhase::Connected {
            return actions;
        }
        let Some(call_id) = self.state.call_id.clone() else {
            return actions;
        };
        let call_type = self.state.call_type.unwrap_or(CallType::Voice);
        let local_lc = local_pk.to_ascii_lowercase();
        let mut added = Vec::new();
        for raw in new_peers {
            let pk = raw.to_ascii_lowercase();
            if pk.is_empty()
                || pk == local_lc
                || self.state.peers.iter().any(|p| p.pubkey == pk)
            {
                continue;
            }
            self.ensure_peer(&pk, "offering");
            added.push(pk);
        }
        if added.is_empty() {
            return actions;
        }
        self.state.is_group = true;
        let all_recipients: Vec<String> =
            self.state.peers.iter().map(|p| p.pubkey.clone()).collect();
        let group_id = self.group_id.clone().or_else(|| Some(call_id.clone()));
        self.group_id = group_id.clone();

        for peer_pubkey in added {
            actions.push(EngineAction::InitiateMeshOffer {
                call_id: call_id.clone(),
                call_type,
                peer_pubkey,
                all_recipients: all_recipients.clone(),
                group_id: group_id.clone(),
            });
        }
        actions
    }

    fn on_bridge_event(
        &mut self,
        event: WebRtcBridgeEvent,
        now_secs: u64,
    ) -> Vec<EngineAction> {
        let mut actions = Vec::new();
        match event {
            WebRtcBridgeEvent::IceCandidate {
                peer_pubkey,
                candidate,
                sdp_mid,
                sdp_m_line_index,
            } => {
                if let Some(call_id) = self.state.call_id.clone()
                    && matches!(
                        self.state.phase,
                        CallPhase::Offering | CallPhase::Connecting | CallPhase::Connected
                    )
                {
                    let peer_lc = peer_pubkey.to_ascii_lowercase();
                    actions.push(EngineAction::SendSignal {
                        to_peers: vec![peer_lc.clone()],
                        all_recipients: vec![peer_lc],
                        signal: CallSignal::IceCandidate {
                            call_id,
                            candidate: IceCandidatePayload {
                                candidate,
                                sdp_mid,
                                sdp_m_line_index,
                            },
                        },
                    });
                }
            }
            WebRtcBridgeEvent::ConnectionState { peer_pubkey, state } => {
                if matches!(self.state.phase, CallPhase::Idle | CallPhase::Ended) {
                    return actions;
                }
                let peer_lc = peer_pubkey.to_ascii_lowercase();
                if let Some(peer) = self.state.peers.iter_mut().find(|p| p.pubkey == peer_lc) {
                    peer.connection_state = state.clone();
                }
                if state == "connected" {
                    if self.state.phase != CallPhase::Connected {
                        self.state.phase = CallPhase::Connected;
                        self.state.connected_at_secs = Some(now_secs);
                        if let Some(call_id) = self.state.call_id.clone() {
                            actions.push(EngineAction::NotifyNativeConnected {
                                call_id,
                                peer_pubkey: peer_lc,
                                is_video: self.state.call_type == Some(CallType::Video),
                            });
                        }
                    }
                } else if state == "failed" || state == "closed" {
                    self.handle_remote_peer_departure(
                        &peer_lc,
                        Some(format!("connection_{state}")),
                        &mut actions,
                    );
                }
            }
            WebRtcBridgeEvent::RemoteTrack {
                peer_pubkey,
                has_video,
            } => {
                let peer_lc = peer_pubkey.to_ascii_lowercase();
                if let Some(peer) = self.state.peers.iter_mut().find(|p| p.pubkey == peer_lc) {
                    peer.has_remote_video = has_video;
                }
            }
            WebRtcBridgeEvent::Quality {
                peer_pubkey: _,
                quality,
            } => {
                self.state.connection_quality = quality;
            }
            WebRtcBridgeEvent::RenegotiationNeeded {
                peer_pubkey,
                sdp,
                sdp_type,
            } => {
                if let Some(call_id) = self.state.call_id.clone()
                    && matches!(self.state.phase, CallPhase::Connecting | CallPhase::Connected)
                {
                    let peer_lc = peer_pubkey.to_ascii_lowercase();
                    if sdp_type == "offer" {
                        self.making_offer.insert(peer_lc.clone());
                    }
                    actions.push(EngineAction::SendSignal {
                        to_peers: vec![peer_lc.clone()],
                        all_recipients: vec![peer_lc],
                        signal: CallSignal::Renegotiate {
                            call_id,
                            sdp,
                            sdp_type,
                        },
                    });
                }
            }
            WebRtcBridgeEvent::PeerEnded { peer_pubkey } => {
                if !matches!(self.state.phase, CallPhase::Idle | CallPhase::Ended) {
                    let peer_lc = peer_pubkey.to_ascii_lowercase();
                    self.handle_remote_peer_departure(
                        &peer_lc,
                        Some("peer_disconnected".to_string()),
                        &mut actions,
                    );
                }
            }
            WebRtcBridgeEvent::ScreenShareState { active } => {
                if !matches!(self.state.phase, CallPhase::Idle | CallPhase::Ended) {
                    self.state.is_screen_sharing = active;
                }
            }
            WebRtcBridgeEvent::Error { message } => {
                log::warn!("WebRTC bridge reported error: {message}");
            }
        }
        actions
    }

    fn on_ring_timeout(&mut self, expected_gen: u64, expected_call_id: &str) -> Vec<EngineAction> {
        let mut actions = Vec::new();
        if self.session_gen != expected_gen
            || self.state.call_id.as_deref() != Some(expected_call_id)
        {
            return actions;
        }
        match self.state.phase {
            CallPhase::Offering => {
                let peers: Vec<String> =
                    self.state.peers.iter().map(|p| p.pubkey.clone()).collect();
                if !peers.is_empty() {
                    actions.push(EngineAction::SendSignal {
                        to_peers: peers.clone(),
                        all_recipients: peers,
                        signal: CallSignal::Hangup {
                            call_id: expected_call_id.to_string(),
                            reason: Some("timeout".to_string()),
                        },
                    });
                }
                self.transition_to_ended(Some("timeout".to_string()), &mut actions);
            }
            CallPhase::IncomingCall => {
                self.transition_to_ended(Some("missed".to_string()), &mut actions);
            }
            _ => {}
        }
        actions
    }

    fn on_connecting_timeout(
        &mut self,
        expected_gen: u64,
        expected_call_id: &str,
    ) -> Vec<EngineAction> {
        let mut actions = Vec::new();
        if self.session_gen != expected_gen
            || self.state.call_id.as_deref() != Some(expected_call_id)
            || self.state.phase != CallPhase::Connecting
        {
            return actions;
        }
        let peers: Vec<String> = self.state.peers.iter().map(|p| p.pubkey.clone()).collect();
        if !peers.is_empty() {
            actions.push(EngineAction::SendSignal {
                to_peers: peers.clone(),
                all_recipients: peers,
                signal: CallSignal::Hangup {
                    call_id: expected_call_id.to_string(),
                    reason: Some("connection_timeout".to_string()),
                },
            });
        }
        self.transition_to_ended(Some("connection_timeout".to_string()), &mut actions);
        actions
    }

    fn on_ended_cleanup(&mut self, expected_gen: u64) -> bool {
        if self.session_gen == expected_gen && self.state.phase == CallPhase::Ended {
            self.clear_to_idle();
            true
        } else {
            false
        }
    }
}

struct AcceptPlan {
    session_gen: u64,
    call_id: String,
    call_type: CallType,
    caller_pubkey: String,
    offer_sdp: String,
    pending_mesh_offers: Vec<(String, String)>,
    initial_mesh_targets: Vec<String>,
    all_recipients: Vec<String>,
    group_id: Option<String>,
    force_relay_only: bool,
    selected_audio_device: Option<String>,
    selected_video_device: Option<String>,
}

// ---------------------------------------------------------------------------
// Reactive Signal Sync, Settings, Proxy & Relay Delivery Helpers
// ---------------------------------------------------------------------------

fn sync_call_signals(snapshot: &ActiveCallState) {
    let desired_tone: u8 = match snapshot.phase {
        CallPhase::IncomingCall => 1,
        CallPhase::Offering => 2,
        _ => 0,
    };
    update_ringtone_audio_mode(desired_tone);
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let overlay_active = snapshot.phase != CallPhase::Idle;
    *ACTIVE_CALL.write() = snapshot.clone();
    let prev_overlay = *crate::lifecycle::CALL_OVERLAY_ACTIVE.peek();
    if prev_overlay != overlay_active {
        *crate::lifecycle::CALL_OVERLAY_ACTIVE.write() = overlay_active;
    }
}

fn current_local_pubkey_hex() -> Result<String, String> {
    if let Ok(pk) = crate::stores::nostr_client::get_cached_pubkey() {
        return Ok(pk.to_hex());
    }
    let raw = crate::stores::auth_store::get_pubkey()
        .ok_or_else(|| "Not signed in".to_string())?;
    let parsed = PublicKey::parse(&raw).map_err(|e| format!("Invalid local pubkey: {e}"))?;
    Ok(parsed.to_hex())
}

fn is_proxy_detected() -> bool {
    let settings_proxy = if dioxus::core::Runtime::try_current().is_some() {
        SETTINGS
            .resolve()
            .proxy_url()
            .peek()
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
    } else {
        false
    };
    settings_proxy || nostrblue_platform::http::is_proxy_active()
}

fn current_call_network_config() -> (Vec<IceServerConfig>, bool, bool) {
    let (custom_servers, force_relay_only) = if dioxus::core::Runtime::try_current().is_some() {
        let calls = SETTINGS.resolve().calls();
        let guard = calls.peek();
        (guard.custom_ice_servers.clone(), guard.force_relay_only)
    } else {
        (Vec::new(), false)
    };
    let proxy_warning_active = is_proxy_detected() && !force_relay_only;
    let mut ice_servers: Vec<IceServerConfig> = custom_servers
        .into_iter()
        .filter(|srv| !srv.urls.is_empty())
        .map(|srv| IceServerConfig {
            urls: srv.urls,
            username: srv.username,
            credential: srv.credential,
        })
        .collect();
    if ice_servers.is_empty() && !force_relay_only {
        ice_servers.push(IceServerConfig {
            urls: DEFAULT_STUN_URLS.iter().map(|u| (*u).to_string()).collect(),
            username: None,
            credential: None,
        });
    }
    (ice_servers, force_relay_only, proxy_warning_active)
}

fn is_sender_blocked(sender_hex: &str) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    let cache = crate::stores::nostr_client::MUTE_LIST_CACHE.peek();
    cache.as_ref().is_some_and(|list| {
        crate::stores::nostr_client::is_user_blocked_cached(sender_hex, &list.blocked_users)
            .unwrap_or(false)
    })
}

fn is_known_unified_chat_contact(sender_hex: &str) -> bool {
    if dioxus::core::Runtime::try_current().is_none() {
        return false;
    }
    use crate::stores::entity_store::EntityStoreExt;
    use nostrblue_protocol::messaging_types::{
        UnifiedChatAvatar, UnifiedChatBucket, UnifiedChatId,
    };
    let sender_lc = sender_hex.to_ascii_lowercase();
    let rows = crate::lifecycle::UNIFIED_CHAT_ROWS.resolve();
    if let Some(row) = rows.peek_entry(&UnifiedChatId::Direct(sender_lc.clone()))
        && row.bucket == UnifiedChatBucket::Known
    {
        return true;
    }
    rows.snapshot_entries().into_iter().any(|(id, row)| {
        if row.bucket != UnifiedChatBucket::Known {
            return false;
        }
        match (&id, &row.avatar) {
            (UnifiedChatId::Direct(key), _) => key
                .split(',')
                .any(|part| part.trim().eq_ignore_ascii_case(&sender_lc)),
            (_, UnifiedChatAvatar::SingleUser(pk)) => pk.eq_ignore_ascii_case(&sender_lc),
            (_, UnifiedChatAvatar::MultiUser(pks)) => {
                pks.iter().any(|pk| pk.eq_ignore_ascii_case(&sender_lc))
            }
            _ => false,
        }
    })
}

fn resolve_display_name(pubkey_hex: &str) -> String {
    crate::stores::profiles::get_cached_profile(pubkey_hex)
        .map(|p| p.get_display_name())
        .unwrap_or_else(|| nostrblue_protocol::truncate_pubkey(pubkey_hex))
}

async fn resolve_target_relays_for_peer(
    recipient_pk: PublicKey,
    local_pk: Option<PublicKey>,
) -> Vec<String> {
    if let Some(e2e) = crate::stores::relay::e2e_override::active_e2e_relay() {
        return vec![e2e];
    }

    // Self-copy targeting: own kind:10050 inbox relays -> own NIP-65 read relays -> write relays.
    if local_pk == Some(recipient_pk) {
        let mut own = crate::stores::relay::nip65::get_dm_relays_10050_only();
        if own.is_empty() {
            own = crate::stores::relay::get_read_relays();
        }
        if own.is_empty() {
            own = crate::stores::relay::get_write_relays();
        }
        return own;
    }

    {
        let cache = PEER_SIGNAL_RELAYS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some((fetched_at, urls)) = cache.get(&recipient_pk)
            && fetched_at.elapsed() < PEER_SIGNAL_RELAYS_TTL
            && !urls.is_empty()
        {
            return urls.clone();
        }
    }

    let mut resolved: Vec<String> = Vec::new();
    if let Some(client) = crate::stores::nostr_client::get_client() {
        let filter = Filter::new()
            .author(recipient_pk)
            .kinds([Kind::InboxRelays, Kind::RelayList])
            .limit(4);

        let mut events: Vec<Event> = client
            .database()
            .query(filter.clone())
            .await
            .unwrap_or_default()
            .into_iter()
            .collect();

        let has_10050 = events.iter().any(|e| e.kind == Kind::InboxRelays);
        if !has_10050
            && let Ok(idx_events) = crate::stores::relay::nip65::fetch_events_from_indexers(
                &client,
                filter,
                Duration::from_secs(3),
            )
            .await
        {
            for ev in &idx_events {
                if ev.verify().is_ok() {
                    let _ = client.database().save_event(ev).await;
                }
            }
            events.extend(idx_events);
        }

        // Priority 1: recipient's NIP-17 kind:10050 inbox relays.
        if let Some(newest_10050) = events
            .iter()
            .filter(|e| e.kind == Kind::InboxRelays)
            .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
        {
            resolved = crate::stores::relay::nip65::parse_dm_relay_list(newest_10050);
        }

        // Priority 2: recipient's NIP-65 kind:10002 read relays.
        if resolved.is_empty()
            && let Some(newest_10002) = events
                .iter()
                .filter(|e| e.kind == Kind::RelayList)
                .max_by_key(|e| (e.created_at, std::cmp::Reverse(e.id)))
        {
            resolved = crate::stores::relay::nip65::parse_relay_list_event(newest_10002)
                .into_iter()
                .filter(|cfg| cfg.read)
                .map(|cfg| cfg.url)
                .collect();
        }
    }

    // Priority 3: connected write relays fallback.
    if resolved.is_empty() {
        resolved = crate::stores::relay::get_write_relays();
    }

    if !resolved.is_empty() {
        let mut cache = PEER_SIGNAL_RELAYS_CACHE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if cache.len() >= 256 {
            cache.retain(|_, (ts, _)| ts.elapsed() < PEER_SIGNAL_RELAYS_TTL);
        }
        cache.insert(recipient_pk, (universal_time::Instant::now(), resolved.clone()));
    }

    resolved
}

fn evaluate_signal_delivery(outcomes: &[(bool, Result<(), String>)]) -> Result<(), String> {
    let mut remote_attempted = 0usize;
    let mut remote_delivered = 0usize;
    let mut last_remote_err: Option<String> = None;

    for (is_self_copy, result) in outcomes {
        if *is_self_copy {
            if let Err(err) = result {
                log::debug!("Best-effort call signal self-copy delivery failed: {err}");
            }
            continue;
        }
        remote_attempted += 1;
        match result {
            Ok(()) => remote_delivered += 1,
            Err(err) => last_remote_err = Some(err.clone()),
        }
    }

    if remote_attempted == 0 {
        return Err("No remote target peer pubkeys for call signal".to_string());
    }
    if remote_delivered > 0 {
        Ok(())
    } else {
        Err(last_remote_err
            .unwrap_or_else(|| "Failed to deliver call signaling event to peer".to_string()))
    }
}

fn check_privacy_lock_for_accept(app_locked: bool, messages_locked: bool) -> Result<(), String> {
    if app_locked || messages_locked {
        Err("Unlock Privacy Lock before accepting this call".to_string())
    } else {
        Ok(())
    }
}

fn ensure_privacy_lock_allows_accept() -> Result<(), String> {
    let app_locked = crate::stores::privacy_lock::is_scope_locked_sync(
        crate::stores::privacy_lock::LockScope::App,
    );
    let messages_locked = crate::stores::privacy_lock::is_scope_locked_sync(
        crate::stores::privacy_lock::LockScope::Messages,
    );
    check_privacy_lock_for_accept(app_locked, messages_locked)
}

fn is_session_current(
    expected_gen: u64,
    auth_gen: u64,
    expected_call_id: Option<&str>,
) -> bool {
    if !crate::stores::auth_store::session_current(auth_gen) {
        return false;
    }
    let engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
    if engine.session_gen != expected_gen {
        return false;
    }
    if let Some(cid) = expected_call_id
        && engine.state.call_id.as_deref() != Some(cid)
    {
        return false;
    }
    !matches!(engine.state.phase, CallPhase::Idle | CallPhase::Ended)
}

async fn teardown_if_no_active_call() {
    let should_teardown = {
        let engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        matches!(engine.state.phase, CallPhase::Idle | CallPhase::Ended)
    };
    if should_teardown {
        webrtc::teardown_all_calls().await;
    }
}

async fn sign_and_publish_call_signal(
    to_peers: &[String],
    self_copy: bool,
    all_recipients: &[String],
    signal: &CallSignal,
    expected_auth_gen: u64,
) -> Result<(), String> {
    if !crate::stores::auth_store::session_current(expected_auth_gen) {
        return Err("Session changed before signing call signal".to_string());
    }
    let signer = crate::stores::signer::get_signer()
        .ok_or_else(|| "No signer attached for call signaling".to_string())?;
    let local_hex = current_local_pubkey_hex()?;
    let local_pk = PublicKey::parse(&local_hex).map_err(|e| format!("Invalid local pubkey: {e}"))?;

    let mut recipient_pks: Vec<PublicKey> = Vec::new();
    for raw in all_recipients {
        if let Ok(pk) = PublicKey::parse(raw.trim())
            && !recipient_pks.contains(&pk)
        {
            recipient_pks.push(pk);
        }
    }
    let mut remote_target_pks: Vec<PublicKey> = Vec::new();
    for raw in to_peers {
        if let Ok(pk) = PublicKey::parse(raw.trim()) {
            if pk != local_pk && !remote_target_pks.contains(&pk) {
                remote_target_pks.push(pk);
            }
            if !recipient_pks.contains(&pk) {
                recipient_pks.push(pk);
            }
        }
    }
    if remote_target_pks.is_empty() {
        return Err("No valid remote target peer pubkeys for call signal".to_string());
    }
    if self_copy && !recipient_pks.contains(&local_pk) {
        recipient_pks.push(local_pk);
    }

    let now_secs = nostrblue_platform::timestamp::now_secs();
    let builder = nip_ac::build_inner_call_event_builder(signal, &recipient_pks, now_secs)?;
    let signed_inner = match &signer {
        crate::stores::signer::SignerType::Keys(keys) => builder
            .finalize(keys)
            .map_err(|e| format!("Failed to sign inner call event: {e}"))?,
        _ => {
            let blue_signer = signer.as_nostr_signer();
            let unsigned = builder.finalize_unsigned(local_pk);
            blue_signer.sign_event(unsigned).await?
        }
    };

    if !crate::stores::auth_store::session_current(expected_auth_gen) {
        return Err("Session changed after signing call signal".to_string());
    }

    let wrap_now = nostrblue_platform::timestamp::now_secs().max(now_secs);
    let mut delivery_targets: Vec<(PublicKey, bool)> = remote_target_pks
        .into_iter()
        .map(|pk| (pk, false))
        .collect();
    if self_copy {
        delivery_targets.push((local_pk, true));
    }

    // P2-03: Fan out relay resolution + ephemeral wrap + publish concurrently across
    // all recipients so multi-peer group signaling stays well within the 20s window,
    // and evaluate remote peer delivery strictly separately from best-effort self-copies.
    let delivery_futs = delivery_targets.into_iter().map(|(target_pk, is_self_copy)| {
        let inner = signed_inner.clone();
        async move {
            let wrap = match nip_ac::wrap_signed_inner_call_event(&inner, target_pk, wrap_now) {
                Ok(ev) => ev,
                Err(err) => return (is_self_copy, Err(err)),
            };
            let relays = resolve_target_relays_for_peer(target_pk, Some(local_pk)).await;
            if !crate::stores::auth_store::session_current(expected_auth_gen) {
                return (
                    is_self_copy,
                    Err("Session changed before publishing call signal".to_string()),
                );
            }
            if relays.is_empty() {
                return (
                    is_self_copy,
                    Err(format!(
                        "No target relays available for peer {}",
                        target_pk.to_hex()
                    )),
                );
            }
            let res = match crate::stores::nostr_client::send_presigned_event_confirmed_classified(
                wrap,
                relays,
                Duration::from_secs(4),
                Duration::from_secs(3),
                false,
            )
            .await
            {
                Ok(outcome) if outcome.any_accepted() || outcome.any_possibly_exposed() => Ok(()),
                Ok(outcome) => Err(outcome.summary_error()),
                Err(err) => Err(err),
            };
            (is_self_copy, res)
        }
    });

    let outcomes = futures::future::join_all(delivery_futs).await;
    evaluate_signal_delivery(&outcomes)
}

fn spawn_bridge_event_pump(expected_gen: u64, auth_gen: u64) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        if engine.bridge_pump_gen == expected_gen {
            return;
        }
        engine.bridge_pump_gen = expected_gen;
    }
    nostrblue_platform::spawn::spawn_forever_catch_unwind("webrtc_bridge_pump", async move {
        loop {
            if !is_session_current(expected_gen, auth_gen, None) {
                break;
            }
            let events = webrtc::drain_bridge_events().await;
            if !is_session_current(expected_gen, auth_gen, None) {
                break;
            }
            for ev in events {
                if !is_session_current(expected_gen, auth_gen, None) {
                    break;
                }
                handle_webrtc_bridge_event(ev).await;
            }
            nostrblue_platform::timer::sleep_ms(50).await;
        }
    });
}

fn spawn_native_call_action_pump(expected_gen: u64, auth_gen: u64) {
    if !cfg!(feature = "mobile_platform") || dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        if engine.native_action_pump_gen == expected_gen {
            return;
        }
        engine.native_action_pump_gen = expected_gen;
    }
    nostrblue_platform::spawn::spawn_forever_catch_unwind("native_call_actions_pump", async move {
        loop {
            if !crate::stores::auth_store::session_current(auth_gen) {
                break;
            }
            let active_call_id = {
                let engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
                if engine.session_gen != expected_gen
                    || matches!(engine.state.phase, CallPhase::Idle | CallPhase::Ended)
                {
                    None
                } else {
                    engine.state.call_id.clone()
                }
            };
            let Some(cur_call_id) = active_call_id else {
                break;
            };
            for (action, action_call_id) in webrtc::drain_native_call_actions() {
                if !action_call_id.is_empty() && action_call_id != cur_call_id {
                    continue;
                }
                match action.as_str() {
                    "accept" => {
                        // P0-25: Fail closed if App or Messages Privacy Lock is locked.
                        if let Err(err) = ensure_privacy_lock_allows_accept() {
                            log::warn!("Blocked native notification call accept: {err}");
                            continue;
                        }
                        if let Err(err) = accept_incoming_call().await {
                            log::warn!("Native notification accept failed: {err}");
                        }
                    }
                    "decline" => {
                        if let Err(err) = reject_incoming_call(Some("declined")).await {
                            log::warn!("Native notification decline failed: {err}");
                        }
                    }
                    "hangup" => {
                        hangup_call(Some("local_hangup")).await;
                    }
                    _ => {}
                }
            }
            nostrblue_platform::timer::sleep_ms(250).await;
        }
    });
}

fn spawn_ring_timers(session_gen: u64, auth_gen: u64, call_id: String) {
    spawn_native_call_action_pump(session_gen, auth_gen);
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let cid_primary = call_id.clone();
    nostrblue_platform::spawn::spawn_forever_catch_unwind("call_ring_timeout", async move {
        nostrblue_platform::timer::sleep(Duration::from_secs(RING_TIMEOUT_SECS)).await;
        if !crate::stores::auth_store::session_current(auth_gen) {
            return;
        }
        let (snapshot, actions, post_gen, pending_hist) = {
            let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
            let actions = engine.on_ring_timeout(session_gen, &cid_primary);
            (
                engine.state.clone(),
                actions,
                engine.session_gen,
                engine.take_pending_history(),
            )
        };
        flush_pending_history(pending_hist);
        if !actions.is_empty() {
            sync_call_signals(&snapshot);
            execute_engine_actions(actions, post_gen, auth_gen).await;
        }
    });

    nostrblue_platform::spawn::spawn_forever_catch_unwind("call_ring_watchdog", async move {
        nostrblue_platform::timer::sleep(Duration::from_secs(RING_WATCHDOG_SECS)).await;
        if !crate::stores::auth_store::session_current(auth_gen) {
            return;
        }
        let (snapshot, actions, post_gen, pending_hist) = {
            let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
            let actions = engine.on_ring_timeout(session_gen, &call_id);
            (
                engine.state.clone(),
                actions,
                engine.session_gen,
                engine.take_pending_history(),
            )
        };
        flush_pending_history(pending_hist);
        if !actions.is_empty() {
            sync_call_signals(&snapshot);
            execute_engine_actions(actions, post_gen, auth_gen).await;
        }
    });
}

fn spawn_connecting_timer(session_gen: u64, auth_gen: u64, call_id: String) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    nostrblue_platform::spawn::spawn_forever_catch_unwind("call_connecting_timeout", async move {
        nostrblue_platform::timer::sleep(Duration::from_secs(CONNECTING_TIMEOUT_SECS)).await;
        if !crate::stores::auth_store::session_current(auth_gen) {
            return;
        }
        let (snapshot, actions, post_gen, pending_hist) = {
            let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
            let actions = engine.on_connecting_timeout(session_gen, &call_id);
            (
                engine.state.clone(),
                actions,
                engine.session_gen,
                engine.take_pending_history(),
            )
        };
        flush_pending_history(pending_hist);
        if !actions.is_empty() {
            sync_call_signals(&snapshot);
            execute_engine_actions(actions, post_gen, auth_gen).await;
        }
    });
}

fn spawn_ended_cleanup_timer(session_gen: u64) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    nostrblue_platform::spawn::spawn_forever_catch_unwind("call_ended_cleanup", async move {
        nostrblue_platform::timer::sleep(Duration::from_secs(2)).await;
        let next_snapshot = {
            let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
            engine
                .on_ended_cleanup(session_gen)
                .then(|| engine.state.clone())
        };
        if let Some(snapshot) = next_snapshot {
            sync_call_signals(&snapshot);
        }
    });
}

async fn flush_ice_candidates(peer_pubkey: &str, candidates: Vec<IceCandidatePayload>) {
    for cand in candidates {
        if let Err(err) = webrtc::add_remote_ice_candidate(
            peer_pubkey,
            &cand.candidate,
            cand.sdp_mid.as_deref(),
            cand.sdp_m_line_index,
        )
        .await
        {
            log::debug!("Failed to add buffered remote ICE candidate for {peer_pubkey}: {err}");
        }
    }
}

async fn execute_engine_actions(
    actions: Vec<EngineAction>,
    expected_gen: u64,
    auth_gen: u64,
) {
    let (ice_servers, force_relay_only, _) = current_call_network_config();
    for action in actions {
        match action {
            EngineAction::SendSignal {
                to_peers,
                all_recipients,
                signal,
            } => {
                if !crate::stores::auth_store::session_current(auth_gen) {
                    continue;
                }
                let requires_active_session = !matches!(
                    signal,
                    CallSignal::Hangup { .. } | CallSignal::Reject { .. }
                );
                if requires_active_session
                    && !is_session_current(expected_gen, auth_gen, Some(signal.call_id()))
                {
                    continue;
                }
                if let Err(err) = sign_and_publish_call_signal(
                    &to_peers,
                    false,
                    &all_recipients,
                    &signal,
                    auth_gen,
                )
                .await
                {
                    log::warn!(
                        "Failed to send NIP-AC signal kind {}: {err}",
                        signal.kind()
                    );
                }
            }
            EngineAction::AcceptMeshOfferAndAnswer {
                call_id,
                peer_pubkey,
                remote_sdp,
            } => {
                if !is_session_current(expected_gen, auth_gen, Some(&call_id)) {
                    continue;
                }
                match webrtc::accept_offer_create_answer(
                    &peer_pubkey,
                    &remote_sdp,
                    &ice_servers,
                    force_relay_only,
                )
                .await
                {
                    Ok(answer_sdp) => {
                        if !is_session_current(expected_gen, auth_gen, Some(&call_id)) {
                            teardown_if_no_active_call().await;
                            continue;
                        }
                        let queued_ice = {
                            let mut engine =
                                CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
                            if engine.session_gen == expected_gen {
                                engine.mark_remote_desc_set_and_drain_ice(&call_id, &peer_pubkey)
                            } else {
                                Vec::new()
                            }
                        };
                        flush_ice_candidates(&peer_pubkey, queued_ice).await;
                        if !is_session_current(expected_gen, auth_gen, Some(&call_id)) {
                            continue;
                        }
                        let signal = CallSignal::Answer {
                            call_id,
                            sdp: answer_sdp,
                        };
                        if let Err(err) = sign_and_publish_call_signal(
                            std::slice::from_ref(&peer_pubkey),
                            false,
                            std::slice::from_ref(&peer_pubkey),
                            &signal,
                            auth_gen,
                        )
                        .await
                        {
                            log::warn!("Failed to publish mesh Answer to {peer_pubkey}: {err}");
                        }
                    }
                    Err(err) => {
                        log::warn!("Failed accepting mesh offer from {peer_pubkey}: {err}");
                    }
                }
            }
            EngineAction::InitiateMeshOffer {
                call_id,
                call_type,
                peer_pubkey,
                all_recipients,
                group_id,
            } => {
                if !is_session_current(expected_gen, auth_gen, Some(&call_id)) {
                    continue;
                }
                match webrtc::create_offer(&peer_pubkey, &ice_servers, force_relay_only).await {
                    Ok(sdp) => {
                        if !is_session_current(expected_gen, auth_gen, Some(&call_id)) {
                            teardown_if_no_active_call().await;
                            continue;
                        }
                        let signal = CallSignal::Offer {
                            call_id,
                            call_type,
                            sdp,
                            recipients: all_recipients.clone(),
                            group_id,
                        };
                        if let Err(err) = sign_and_publish_call_signal(
                            std::slice::from_ref(&peer_pubkey),
                            false,
                            &all_recipients,
                            &signal,
                            auth_gen,
                        )
                        .await
                        {
                            log::warn!("Failed to publish mesh Offer to {peer_pubkey}: {err}");
                        }
                    }
                    Err(err) => {
                        log::warn!("Failed creating mesh offer for {peer_pubkey}: {err}");
                    }
                }
            }
            EngineAction::ApplyRemoteAnswer {
                call_id,
                peer_pubkey,
                remote_sdp,
            } => {
                if !is_session_current(expected_gen, auth_gen, Some(&call_id)) {
                    continue;
                }
                match webrtc::apply_remote_answer(&peer_pubkey, &remote_sdp).await {
                    Ok(()) => {
                        if !is_session_current(expected_gen, auth_gen, Some(&call_id)) {
                            continue;
                        }
                        let queued_ice = {
                            let mut engine =
                                CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
                            if engine.session_gen == expected_gen {
                                engine.mark_remote_desc_set_and_drain_ice(&call_id, &peer_pubkey)
                            } else {
                                Vec::new()
                            }
                        };
                        flush_ice_candidates(&peer_pubkey, queued_ice).await;
                    }
                    Err(err) => {
                        log::warn!("Failed applying remote answer from {peer_pubkey}: {err}");
                    }
                }
            }
            EngineAction::AddRemoteIceCandidate {
                peer_pubkey,
                candidate,
            } => {
                if !is_session_current(expected_gen, auth_gen, None) {
                    continue;
                }
                if let Err(err) = webrtc::add_remote_ice_candidate(
                    &peer_pubkey,
                    &candidate.candidate,
                    candidate.sdp_mid.as_deref(),
                    candidate.sdp_m_line_index,
                )
                .await
                {
                    log::debug!("Failed adding remote ICE candidate for {peer_pubkey}: {err}");
                }
            }
            EngineAction::RollbackLocalDescription { peer_pubkey } => {
                if !is_session_current(expected_gen, auth_gen, None) {
                    continue;
                }
                if let Err(err) = webrtc::rollback_local_description(&peer_pubkey).await {
                    log::warn!("Failed rolling back local description for {peer_pubkey}: {err}");
                }
            }
            EngineAction::ApplyRenegotiate {
                call_id,
                peer_pubkey,
                remote_sdp,
                sdp_type,
                polite,
            } => {
                if !is_session_current(expected_gen, auth_gen, Some(&call_id)) {
                    continue;
                }
                match webrtc::apply_renegotiate(
                    &peer_pubkey,
                    &remote_sdp,
                    &sdp_type,
                    &ice_servers,
                    force_relay_only,
                    polite,
                )
                .await
                {
                    Ok(Some(answer_sdp)) => {
                        if !is_session_current(expected_gen, auth_gen, Some(&call_id)) {
                            continue;
                        }
                        // Canonical NIP-AC renegotiation answers MUST be published as
                        // `kind:25051` (`CallSignal::Answer`) rather than `kind:25055`
                        // (`sdp-type="answer"`), which peers treat as a new offer.
                        let signal = CallSignal::Answer {
                            call_id,
                            sdp: answer_sdp,
                        };
                        if let Err(err) = sign_and_publish_call_signal(
                            std::slice::from_ref(&peer_pubkey),
                            false,
                            std::slice::from_ref(&peer_pubkey),
                            &signal,
                            auth_gen,
                        )
                        .await
                        {
                            log::warn!(
                                "Failed publishing renegotiation answer to {peer_pubkey}: {err}"
                            );
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        log::warn!("Failed applying renegotiation for {peer_pubkey}: {err}");
                    }
                }
            }
            EngineAction::ClosePeer { peer_pubkey } => {
                webrtc::close_peer(&peer_pubkey).await;
            }
            EngineAction::TeardownAll => {
                webrtc::teardown_all_calls().await;
            }
            EngineAction::NotifyNativeRinging {
                call_id,
                caller_pubkey,
                is_video,
            } => {
                if !is_session_current(expected_gen, auth_gen, Some(&call_id)) {
                    continue;
                }
                let caller_name = resolve_display_name(&caller_pubkey);
                webrtc::notify_native_call_ringing(&call_id, &caller_name, is_video);
            }
            EngineAction::NotifyNativeConnected {
                call_id,
                peer_pubkey,
                is_video,
            } => {
                if !is_session_current(expected_gen, auth_gen, Some(&call_id)) {
                    continue;
                }
                let peer_name = resolve_display_name(&peer_pubkey);
                webrtc::notify_native_call_connected(&call_id, &peer_name, is_video);
            }
            EngineAction::NotifyNativeEnded => {
                webrtc::notify_native_call_ended();
            }
            EngineAction::SpawnRingTimers {
                session_gen,
                call_id,
            } => {
                spawn_ring_timers(session_gen, auth_gen, call_id);
            }
            EngineAction::SpawnConnectingTimer {
                session_gen,
                call_id,
            } => {
                spawn_connecting_timer(session_gen, auth_gen, call_id);
            }
            EngineAction::ScheduleEndedCleanup { session_gen } => {
                spawn_ended_cleanup_timer(session_gen);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Public Store API
// ---------------------------------------------------------------------------

/// Stamp the unix timestamp when the NIP-AC signaling watcher started.
pub fn set_watcher_init_timestamp(now_secs: u64) {
    if dioxus::core::Runtime::try_current().is_some() {
        *CALL_WATCHER_INIT_SECS.write() = now_secs;
    }
}

/// Immediately dismiss the `Ended`-call overlay and return to `CallPhase::Idle`.
pub fn dismiss_ended_call() {
    let next_snapshot = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        engine.dismiss_ended().then(|| engine.state.clone())
    };
    if let Some(snapshot) = next_snapshot {
        sync_call_signals(&snapshot);
    }
}

/// Read the current local microphone mute flag without subscribing to `ACTIVE_CALL`.
pub fn is_local_muted() -> bool {
    let engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
    engine.state.is_muted
}

/// Disconnect any active NIP-AC WebRTC call when a full SOCKS5/Tor proxy becomes
/// active mid-call so direct P2P / unproxied UDP media cannot leak the real IP.
pub async fn disconnect_for_full_proxy_if_active() {
    if !nostrblue_platform::http::is_full_proxy_active() {
        return;
    }
    let has_active_call = {
        let engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        !matches!(engine.state.phase, CallPhase::Idle | CallPhase::Ended)
    };
    if has_active_call {
        log::info!(
            "Full SOCKS5/Tor proxy activated mid-call; disconnecting active WebRTC call"
        );
        hangup_call(Some("proxy_enabled")).await;
    }
}

async fn abort_call_if_generation(expected_gen: u64, auth_gen: u64, reason: &str) {
    let (maybe_ended, pending_hist) = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        let res = engine.abort_if_generation(expected_gen, reason);
        (res, engine.take_pending_history())
    };
    flush_pending_history(pending_hist);
    if let Some((ended_snapshot, actions, post_gen)) = maybe_ended {
        sync_call_signals(&ended_snapshot);
        execute_engine_actions(actions, post_gen, auth_gen).await;
    } else {
        teardown_if_no_active_call().await;
    }
}

/// Start an outgoing 1:1 or group WebRTC call to `peer_pubkeys` and return its `call_id`.
pub async fn start_call(
    peer_pubkeys: Vec<String>,
    call_type: CallType,
) -> Result<String, String> {
    let auth_gen = crate::stores::auth_store::session_generation();
    let local_pk = current_local_pubkey_hex()?;
    let mut normalized_peers = Vec::new();
    for raw in peer_pubkeys {
        let parsed = PublicKey::parse(raw.trim())
            .map_err(|e| format!("Invalid peer pubkey '{raw}': {e}"))?;
        let hex = parsed.to_hex();
        if hex != local_pk && !normalized_peers.contains(&hex) {
            normalized_peers.push(hex);
        }
    }
    if normalized_peers.is_empty() {
        return Err("At least one remote peer is required to start a call".to_string());
    }

    let (ice_servers, force_relay_only, proxy_warning_active) = current_call_network_config();
    let call_id = uuid::Uuid::new_v4().to_string();
    let now_secs = nostrblue_platform::timestamp::now_secs();

    // W2-P1-03: Reserve the call session generation BEFORE awaiting `getUserMedia`
    // so overlapping calls, hangups, or logouts cannot race or leak live media tracks.
    let (session_gen, audio_dev, video_dev, snapshot) = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        let audio_dev = engine.state.selected_audio_device.clone();
        let video_dev = engine.state.selected_video_device.clone();
        let next_gen = engine.begin_outgoing(OutgoingCallParams {
            call_id: call_id.clone(),
            local_pk,
            peer_pubkeys: normalized_peers.clone(),
            call_type,
            now_secs,
            force_relay_only,
            proxy_warning_active,
        })?;
        (next_gen, audio_dev, video_dev, engine.state.clone())
    };
    sync_call_signals(&snapshot);

    if let Err(err) = webrtc::ensure_webrtc_script_loaded().await {
        abort_call_if_generation(session_gen, auth_gen, "media_error").await;
        return Err(err);
    }
    if !is_session_current(session_gen, auth_gen, Some(&call_id)) {
        return Err("Call cancelled".to_string());
    }

    if let Err(err) = webrtc::start_local_media(
        call_type == CallType::Video,
        audio_dev.as_deref(),
        video_dev.as_deref(),
    )
    .await
    {
        abort_call_if_generation(session_gen, auth_gen, "media_error").await;
        return Err(err);
    }
    if !is_session_current(session_gen, auth_gen, Some(&call_id)) {
        teardown_if_no_active_call().await;
        return Err("Call cancelled".to_string());
    }

    spawn_bridge_event_pump(session_gen, auth_gen);
    spawn_ring_timers(session_gen, auth_gen, call_id.clone());

    let group_id = (normalized_peers.len() > 1).then(|| call_id.clone());
    let mut created_offers: Vec<(String, String)> = Vec::with_capacity(normalized_peers.len());
    let mut last_err: Option<String> = None;

    for peer_pk in &normalized_peers {
        if !is_session_current(session_gen, auth_gen, Some(&call_id)) {
            teardown_if_no_active_call().await;
            return Err("Call cancelled".to_string());
        }
        match webrtc::create_offer(peer_pk, &ice_servers, force_relay_only).await {
            Ok(sdp) => {
                if !is_session_current(session_gen, auth_gen, Some(&call_id)) {
                    teardown_if_no_active_call().await;
                    return Err("Call cancelled".to_string());
                }
                created_offers.push((peer_pk.clone(), sdp));
            }
            Err(err) => {
                log::warn!("Failed creating WebRTC offer for {peer_pk}: {err}");
                last_err = Some(err);
            }
        }
    }

    // P2-03: Publish per-peer offers concurrently via join_all so group calls
    // stay well inside NIP-AC's 20-second freshness window.
    let publish_futs = created_offers.into_iter().map(|(peer_pk, sdp)| {
        let cid = call_id.clone();
        let recipients = normalized_peers.clone();
        let gid = group_id.clone();
        async move {
            if !is_session_current(session_gen, auth_gen, Some(&cid)) {
                return (peer_pk, Err("Call cancelled".to_string()));
            }
            let signal = CallSignal::Offer {
                call_id: cid,
                call_type,
                sdp,
                recipients: recipients.clone(),
                group_id: gid,
            };
            let res = sign_and_publish_call_signal(
                std::slice::from_ref(&peer_pk),
                false,
                &recipients,
                &signal,
                auth_gen,
            )
            .await;
            (peer_pk, res)
        }
    });

    let publish_results = futures::future::join_all(publish_futs).await;
    if !is_session_current(session_gen, auth_gen, Some(&call_id)) {
        teardown_if_no_active_call().await;
        return Err("Call cancelled".to_string());
    }

    let mut sent_any = false;
    for (peer_pk, res) in publish_results {
        match res {
            Ok(()) => sent_any = true,
            Err(err) => {
                log::warn!("Failed publishing call offer to {peer_pk}: {err}");
                last_err = Some(err);
            }
        }
    }

    if !sent_any {
        abort_call_if_generation(session_gen, auth_gen, "offer_failed").await;
        return Err(last_err.unwrap_or_else(|| "Failed to send call offer".to_string()));
    }

    Ok(call_id)
}

/// Accept the currently ringing incoming call, preserving pre-session ICE candidates
/// and initiating lower-pubkey callee-to-callee mesh connections when in a group call.
pub async fn accept_incoming_call() -> Result<(), String> {
    // P0-25: Fail closed when App or Messages Privacy Lock is engaged so lockscreen
    // notification intents or stale actions can never open mic/camera behind the lock.
    ensure_privacy_lock_allows_accept()?;

    let auth_gen = crate::stores::auth_store::session_generation();
    let local_pk = current_local_pubkey_hex()?;
    let (plan, snapshot) = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        let plan = engine.prepare_accept_incoming(&local_pk)?;
        (plan, engine.state.clone())
    };
    sync_call_signals(&snapshot);

    if let Err(err) = webrtc::ensure_webrtc_script_loaded().await {
        abort_call_if_generation(plan.session_gen, auth_gen, "media_error").await;
        return Err(err);
    }
    if !is_session_current(plan.session_gen, auth_gen, Some(&plan.call_id)) {
        return Err("Call cancelled".to_string());
    }

    if let Err(err) = webrtc::start_local_media(
        plan.call_type == CallType::Video,
        plan.selected_audio_device.as_deref(),
        plan.selected_video_device.as_deref(),
    )
    .await
    {
        abort_call_if_generation(plan.session_gen, auth_gen, "media_error").await;
        return Err(err);
    }
    if !is_session_current(plan.session_gen, auth_gen, Some(&plan.call_id)) {
        teardown_if_no_active_call().await;
        return Err("Call cancelled".to_string());
    }

    spawn_bridge_event_pump(plan.session_gen, auth_gen);
    spawn_connecting_timer(plan.session_gen, auth_gen, plan.call_id.clone());

    let (ice_servers, _, _) = current_call_network_config();
    let answer_sdp = match webrtc::accept_offer_create_answer(
        &plan.caller_pubkey,
        &plan.offer_sdp,
        &ice_servers,
        plan.force_relay_only,
    )
    .await
    {
        Ok(sdp) => sdp,
        Err(err) => {
            abort_call_if_generation(plan.session_gen, auth_gen, "answer_failed").await;
            return Err(err);
        }
    };
    if !is_session_current(plan.session_gen, auth_gen, Some(&plan.call_id)) {
        teardown_if_no_active_call().await;
        return Err("Call cancelled".to_string());
    }

    let caller_ice = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        if engine.session_gen == plan.session_gen {
            engine.mark_remote_desc_set_and_drain_ice(&plan.call_id, &plan.caller_pubkey)
        } else {
            Vec::new()
        }
    };
    flush_ice_candidates(&plan.caller_pubkey, caller_ice).await;
    if !is_session_current(plan.session_gen, auth_gen, Some(&plan.call_id)) {
        teardown_if_no_active_call().await;
        return Err("Call cancelled".to_string());
    }

    // Publish Answer to caller AND best-effort self-copy to local_pk so other signed-in
    // devices stop ringing. Remote delivery to caller_pubkey is evaluated independently
    // from the self-copy (P2-03).
    let answer_signal = CallSignal::Answer {
        call_id: plan.call_id.clone(),
        sdp: answer_sdp,
    };
    if let Err(err) = sign_and_publish_call_signal(
        std::slice::from_ref(&plan.caller_pubkey),
        true,
        std::slice::from_ref(&plan.caller_pubkey),
        &answer_signal,
        auth_gen,
    )
    .await
    {
        abort_call_if_generation(plan.session_gen, auth_gen, "answer_send_failed").await;
        return Err(err);
    }
    if !is_session_current(plan.session_gen, auth_gen, Some(&plan.call_id)) {
        teardown_if_no_active_call().await;
        return Err("Call cancelled".to_string());
    }

    // Answer any additional peer mesh offers queued while ringing.
    let mut mesh_answers_to_send: Vec<(String, String)> = Vec::new();
    for (mesh_peer, remote_sdp) in plan.pending_mesh_offers {
        if !is_session_current(plan.session_gen, auth_gen, Some(&plan.call_id)) {
            teardown_if_no_active_call().await;
            return Err("Call cancelled".to_string());
        }
        match webrtc::accept_offer_create_answer(
            &mesh_peer,
            &remote_sdp,
            &ice_servers,
            plan.force_relay_only,
        )
        .await
        {
            Ok(mesh_answer_sdp) => {
                if !is_session_current(plan.session_gen, auth_gen, Some(&plan.call_id)) {
                    teardown_if_no_active_call().await;
                    return Err("Call cancelled".to_string());
                }
                let queued_ice = {
                    let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
                    if engine.session_gen == plan.session_gen {
                        engine.mark_remote_desc_set_and_drain_ice(&plan.call_id, &mesh_peer)
                    } else {
                        Vec::new()
                    }
                };
                flush_ice_candidates(&mesh_peer, queued_ice).await;
                mesh_answers_to_send.push((mesh_peer, mesh_answer_sdp));
            }
            Err(err) => {
                log::warn!("Failed answering queued mesh offer from {mesh_peer}: {err}");
            }
        }
    }
    if !mesh_answers_to_send.is_empty() {
        let futs = mesh_answers_to_send.into_iter().map(|(mesh_peer, sdp)| {
            let cid = plan.call_id.clone();
            let sgen = plan.session_gen;
            async move {
                if !is_session_current(sgen, auth_gen, Some(&cid)) {
                    return;
                }
                let mesh_answer = CallSignal::Answer { call_id: cid, sdp };
                let _ = sign_and_publish_call_signal(
                    std::slice::from_ref(&mesh_peer),
                    false,
                    std::slice::from_ref(&mesh_peer),
                    &mesh_answer,
                    auth_gen,
                )
                .await;
            }
        });
        let _ = futures::future::join_all(futs).await;
    }

    // Initial callee-to-callee mesh: initiate offers toward peers where `local_pk < peer_pk`.
    let mut mesh_offers_to_send: Vec<(String, String)> = Vec::new();
    for mesh_peer in plan.initial_mesh_targets {
        if !is_session_current(plan.session_gen, auth_gen, Some(&plan.call_id)) {
            teardown_if_no_active_call().await;
            return Err("Call cancelled".to_string());
        }
        match webrtc::create_offer(&mesh_peer, &ice_servers, plan.force_relay_only).await {
            Ok(mesh_sdp) => {
                if !is_session_current(plan.session_gen, auth_gen, Some(&plan.call_id)) {
                    teardown_if_no_active_call().await;
                    return Err("Call cancelled".to_string());
                }
                mesh_offers_to_send.push((mesh_peer, mesh_sdp));
            }
            Err(err) => {
                log::warn!("Failed creating initial mesh offer for {mesh_peer}: {err}");
            }
        }
    }
    if !mesh_offers_to_send.is_empty() {
        let futs = mesh_offers_to_send.into_iter().map(|(mesh_peer, mesh_sdp)| {
            let cid = plan.call_id.clone();
            let recipients = plan.all_recipients.clone();
            let gid = plan.group_id.clone();
            let call_type = plan.call_type;
            let sgen = plan.session_gen;
            async move {
                if !is_session_current(sgen, auth_gen, Some(&cid)) {
                    return;
                }
                let mesh_offer = CallSignal::Offer {
                    call_id: cid,
                    call_type,
                    sdp: mesh_sdp,
                    recipients: recipients.clone(),
                    group_id: gid,
                };
                if let Err(err) = sign_and_publish_call_signal(
                    std::slice::from_ref(&mesh_peer),
                    false,
                    &recipients,
                    &mesh_offer,
                    auth_gen,
                )
                .await
                {
                    log::warn!("Failed sending initial mesh offer to {mesh_peer}: {err}");
                }
            }
        });
        let _ = futures::future::join_all(futs).await;
    }

    Ok(())
}

/// Reject the currently ringing incoming call, notifying both the caller and other own devices.
pub async fn reject_incoming_call(reason: Option<&str>) -> Result<(), String> {
    let auth_gen = crate::stores::auth_store::session_generation();
    let local_pk = current_local_pubkey_hex()?;
    let now_secs = nostrblue_platform::timestamp::now_secs();
    let (call_id, caller_pubkey, snapshot, pending_hist) = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        if engine.state.phase != CallPhase::IncomingCall {
            return Err("No incoming call to reject".to_string());
        }
        engine.local_pk = Some(local_pk.to_ascii_lowercase());
        let call_id = engine
            .state
            .call_id
            .clone()
            .ok_or_else(|| "Incoming call missing call_id".to_string())?;
        let caller_pubkey = engine
            .state
            .caller_pubkey
            .clone()
            .ok_or_else(|| "Incoming call missing caller pubkey".to_string())?;
        engine.capture_history_before_end(reason.or(Some("declined")), now_secs);
        engine.mark_call_completed(&call_id);
        engine.session_gen = engine.session_gen.wrapping_add(1);
        engine.clear_to_idle();
        (
            call_id,
            caller_pubkey,
            engine.state.clone(),
            engine.take_pending_history(),
        )
    };
    flush_pending_history(pending_hist);
    sync_call_signals(&snapshot);
    webrtc::notify_native_call_ended();

    let signal = CallSignal::Reject {
        call_id,
        reason: reason.map(str::to_string),
    };
    sign_and_publish_call_signal(
        std::slice::from_ref(&caller_pubkey),
        true,
        std::slice::from_ref(&caller_pubkey),
        &signal,
        auth_gen,
    )
    .await
}

/// Hang up the active call (or reject if still ringing), tear down WebRTC, and notify peers.
pub async fn hangup_call(reason: Option<&str>) {
    let auth_gen = crate::stores::auth_store::session_generation();
    let now_secs = nostrblue_platform::timestamp::now_secs();
    let (prev_phase, call_id, peer_pubkeys, caller_pubkey, snapshot, session_gen, pending_hist) = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(engine.state.phase, CallPhase::Idle | CallPhase::Ended) {
            return;
        }
        let prev_phase = engine.state.phase;
        let call_id = engine.state.call_id.clone();
        let peer_pubkeys: Vec<String> = engine
            .state
            .peers
            .iter()
            .map(|p| p.pubkey.clone())
            .collect();
        let caller_pubkey = engine.state.caller_pubkey.clone();
        let effective_reason = if prev_phase == CallPhase::IncomingCall {
            reason.or(Some("declined"))
        } else {
            reason.or(Some("local_hangup"))
        };
        engine.capture_history_before_end(effective_reason, now_secs);
        if let Some(ref cid) = call_id {
            engine.mark_call_completed(cid);
        }
        engine.session_gen = engine.session_gen.wrapping_add(1);
        let next_gen = engine.session_gen;
        engine.clear_active_session_fields();
        engine.state.phase = CallPhase::Ended;
        engine.state.end_reason = reason
            .map(str::to_string)
            .or_else(|| Some("local_hangup".to_string()));
        engine.state.is_screen_sharing = false;
        (
            prev_phase,
            call_id,
            peer_pubkeys,
            caller_pubkey,
            engine.state.clone(),
            next_gen,
            engine.take_pending_history(),
        )
    };
    flush_pending_history(pending_hist);
    sync_call_signals(&snapshot);
    webrtc::teardown_all_calls().await;
    webrtc::notify_native_call_ended();
    spawn_ended_cleanup_timer(session_gen);

    if let Some(call_id) = call_id {
        if prev_phase == CallPhase::IncomingCall {
            if let Some(caller_pk) = caller_pubkey {
                let signal = CallSignal::Reject {
                    call_id,
                    reason: reason.map(str::to_string),
                };
                let _ = sign_and_publish_call_signal(
                    std::slice::from_ref(&caller_pk),
                    true,
                    std::slice::from_ref(&caller_pk),
                    &signal,
                    auth_gen,
                )
                .await;
            }
        } else if !peer_pubkeys.is_empty() {
            let signal = CallSignal::Hangup {
                call_id,
                reason: reason.map(str::to_string),
            };
            let _ = sign_and_publish_call_signal(
                &peer_pubkeys,
                false,
                &peer_pubkeys,
                &signal,
                auth_gen,
            )
            .await;
        }
    }
}

/// Toggle local microphone mute state and return the new `is_muted` value.
///
/// Updates `CALL_ENGINE` without rewriting `ACTIVE_CALL` so toggling mic mute
/// never triggers a re-render of `<video>` tiles in `ActiveCallOverlay`.
pub async fn toggle_mute() -> Result<bool, String> {
    let (expected_gen, next_muted) = {
        let engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(engine.state.phase, CallPhase::Idle | CallPhase::Ended) {
            return Err("No active call".to_string());
        }
        (engine.session_gen, !engine.state.is_muted)
    };
    webrtc::set_audio_muted(next_muted).await?;
    let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
    if engine.session_gen != expected_gen
        || matches!(engine.state.phase, CallPhase::Idle | CallPhase::Ended)
    {
        return Ok(engine.state.is_muted);
    }
    engine.state.is_muted = next_muted;
    Ok(next_muted)
}

/// Toggle local camera video track and return the new `is_video_enabled` value.
pub async fn toggle_video() -> Result<bool, String> {
    let (expected_gen, next_enabled) = {
        let engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(engine.state.phase, CallPhase::Idle | CallPhase::Ended) {
            return Err("No active call".to_string());
        }
        (engine.session_gen, !engine.state.is_video_enabled)
    };
    webrtc::set_video_enabled(next_enabled).await?;
    let snapshot = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        if engine.session_gen != expected_gen
            || matches!(engine.state.phase, CallPhase::Idle | CallPhase::Ended)
        {
            return Ok(engine.state.is_video_enabled);
        }
        engine.state.is_video_enabled = next_enabled;
        engine.state.clone()
    };
    sync_call_signals(&snapshot);
    Ok(next_enabled)
}

/// Toggle screen sharing and return whether screen sharing is now active.
pub async fn toggle_screen_share() -> Result<bool, String> {
    let (expected_gen, desired) = {
        let engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        if matches!(engine.state.phase, CallPhase::Idle | CallPhase::Ended) {
            return Err("No active call".to_string());
        }
        (engine.session_gen, !engine.state.is_screen_sharing)
    };
    let active = webrtc::set_screen_share(desired).await?;
    let snapshot = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        if engine.session_gen != expected_gen
            || matches!(engine.state.phase, CallPhase::Idle | CallPhase::Ended)
        {
            return Ok(engine.state.is_screen_sharing);
        }
        engine.state.is_screen_sharing = active;
        engine.state.clone()
    };
    sync_call_signals(&snapshot);
    Ok(active)
}

/// Switch active microphone (`audioinput`) device.
pub async fn switch_audio_device(device_id: String) -> Result<(), String> {
    webrtc::switch_media_device("audioinput", &device_id).await?;
    let snapshot = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        engine.state.selected_audio_device = Some(device_id);
        engine.state.clone()
    };
    sync_call_signals(&snapshot);
    Ok(())
}

/// Switch active camera (`videoinput`) device.
pub async fn switch_video_device(device_id: String) -> Result<(), String> {
    webrtc::switch_media_device("videoinput", &device_id).await?;
    let snapshot = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        engine.state.selected_video_device = Some(device_id);
        engine.state.clone()
    };
    sync_call_signals(&snapshot);
    Ok(())
}

/// Switch active speaker (`audiooutput`) device on browsers supporting `setSinkId`.
pub async fn switch_audio_output_device(device_id: String) -> Result<(), String> {
    webrtc::switch_media_device("audiooutput", &device_id).await?;
    let snapshot = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        engine.state.selected_audio_output_device = Some(device_id);
        engine.state.clone()
    };
    sync_call_signals(&snapshot);
    Ok(())
}

/// Minimize or expand the active call overlay.
pub fn set_minimized(minimized: bool) {
    let snapshot = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        engine.state.is_minimized = minimized;
        engine.state.clone()
    };
    sync_call_signals(&snapshot);
}

/// Validate, decrypt, verify, and process an incoming NIP-AC `kind:21059` gift wrap.
pub async fn handle_incoming_wrap(
    wrap_event: nostr::event::Event,
    is_known_contact: bool,
    is_following: bool,
) {
    let auth_gen = crate::stores::auth_store::session_generation();
    let (calls_enabled, allowlist, force_relay_only) =
        if dioxus::core::Runtime::try_current().is_some() {
            let calls = SETTINGS.resolve().calls();
            let guard = calls.peek();
            (guard.calls_enabled, guard.allowlist, guard.force_relay_only)
        } else {
            return;
        };
    if !calls_enabled {
        return;
    }

    let Ok(local_pk_hex) = current_local_pubkey_hex() else {
        return;
    };
    let Ok(local_pk) = PublicKey::parse(&local_pk_hex) else {
        return;
    };

    let now_secs = nostrblue_platform::timestamp::now_secs();
    let init_ts = *CALL_WATCHER_INIT_SECS.peek();

    // P0-21: Enforce kind, ciphertext ceiling, outer `p`-tag recipient binding,
    // freshness, init cutoff, and outer Schnorr sig strictly BEFORE NIP-44 decrypt.
    if let Err(err) = nip_ac::validate_outer_call_wrap(&wrap_event, local_pk, now_secs, init_ts) {
        log::debug!("Dropped incoming call wrap {}: {err}", wrap_event.id);
        return;
    }

    let Some(signer) = crate::stores::signer::get_signer() else {
        return;
    };
    let inner_json = match signer
        .as_nostr_signer()
        .nip44_decrypt(&wrap_event.pubkey, &wrap_event.content)
        .await
    {
        Ok(json) => json,
        Err(err) => {
            log::debug!("Failed decrypting incoming call wrap {}: {err}", wrap_event.id);
            return;
        }
    };

    // W2-P1-03: Abort if account logged out or switched during async NIP-44 decrypt.
    if !crate::stores::auth_store::session_current(auth_gen) {
        return;
    }

    let envelope =
        match nip_ac::verify_and_parse_inner_call_json(&inner_json, local_pk, now_secs, init_ts) {
            Ok(env) => env,
            Err(err) => {
                log::debug!(
                    "Rejected inner call signaling event in wrap {}: {err}",
                    wrap_event.id
                );
                return;
            }
        };

    if envelope.sender_pubkey != local_pk_hex && is_sender_blocked(&envelope.sender_pubkey) {
        log::debug!(
            "Suppressed incoming call signal from blocked user {}",
            envelope.sender_pubkey
        );
        return;
    }

    let effective_is_following =
        is_following || crate::stores::nostr_client::is_following_cached(&envelope.sender_pubkey);
    let effective_is_known_contact = is_known_contact
        || effective_is_following
        || is_known_unified_chat_contact(&envelope.sender_pubkey);
    let proxy_warning_active = is_proxy_detected() && !force_relay_only;

    let ctx = IncomingContext {
        local_pk: local_pk_hex,
        now_secs,
        allowlist,
        is_known_contact: effective_is_known_contact,
        is_following: effective_is_following,
        force_relay_only,
        proxy_warning_active,
    };

    if !crate::stores::auth_store::session_current(auth_gen) {
        return;
    }

    let (snapshot, actions, post_gen, pending_hist) = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        let actions = engine.on_incoming_envelope(envelope, &ctx);
        (
            engine.state.clone(),
            actions,
            engine.session_gen,
            engine.take_pending_history(),
        )
    };
    flush_pending_history(pending_hist);
    sync_call_signals(&snapshot);
    execute_engine_actions(actions, post_gen, auth_gen).await;
}

/// Process a single event emitted by the platform WebRTC bridge.
pub async fn handle_webrtc_bridge_event(event: WebRtcBridgeEvent) {
    let auth_gen = crate::stores::auth_store::session_generation();
    let now_secs = nostrblue_platform::timestamp::now_secs();
    let (snapshot, actions, post_gen, pending_hist) = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        let actions = engine.on_bridge_event(event, now_secs);
        (
            engine.state.clone(),
            actions,
            engine.session_gen,
            engine.take_pending_history(),
        )
    };
    flush_pending_history(pending_hist);
    sync_call_signals(&snapshot);
    execute_engine_actions(actions, post_gen, auth_gen).await;
}

/// Pure in-memory signal and engine reset (used by `account_reset::reset_account_signals`
/// and its host registry test without spawning platform WebRTC tasks).
pub fn reset_call_signals_in_memory() {
    update_ringtone_audio_mode(0);
    {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        engine.reset();
    }
    PEER_SIGNAL_RELAYS_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    if dioxus::core::Runtime::try_current().is_some() {
        *ACTIVE_CALL.write() = ActiveCallState::default();
        *CALL_WATCHER_INIT_SECS.write() = 0;
        *crate::lifecycle::CALL_OVERLAY_ACTIVE.write() = false;
    }
}

/// Full logout / vault-lock call reset: clears all reactive signals and internal
/// engine state, tears down active WebRTC peers/streams, and dismisses native call UI.
pub fn reset_call_state() {
    reset_call_signals_in_memory();
    if dioxus::core::Runtime::try_current().is_some() {
        nostrblue_platform::spawn::spawn_forever_catch_unwind("call_reset_teardown", async {
            webrtc::teardown_all_calls().await;
        });
    }
    webrtc::notify_native_call_ended();
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE_NOW: u64 = 1_770_000_500;

    fn pk(byte: u8) -> String {
        format!("{byte:02x}").repeat(32)
    }

    fn envelope(
        sender: &str,
        recipient: &str,
        event_id: &str,
        signal: CallSignal,
    ) -> VerifiedCallEnvelope {
        VerifiedCallEnvelope {
            sender_pubkey: sender.to_string(),
            recipient_pubkeys: vec![recipient.to_string()],
            created_at: BASE_NOW,
            inner_event_id: event_id.to_string(),
            signal,
        }
    }

    fn envelope_with_recipients(
        sender: &str,
        recipients: Vec<String>,
        event_id: &str,
        signal: CallSignal,
    ) -> VerifiedCallEnvelope {
        VerifiedCallEnvelope {
            sender_pubkey: sender.to_string(),
            recipient_pubkeys: recipients,
            created_at: BASE_NOW,
            inner_event_id: event_id.to_string(),
            signal,
        }
    }

    fn ctx(local: &str) -> IncomingContext {
        IncomingContext {
            local_pk: local.to_string(),
            now_secs: BASE_NOW,
            allowlist: CallAllowlist::Everyone,
            is_known_contact: false,
            is_following: true,
            force_relay_only: false,
            proxy_warning_active: false,
        }
    }

    fn sample_ice(n: u8) -> IceCandidatePayload {
        IceCandidatePayload {
            candidate: format!("candidate:{n} 1 UDP 100 198.51.100.{n} 500{n} typ host"),
            sdp_mid: Some("0".to_string()),
            sdp_m_line_index: Some(0),
        }
    }

    #[test]
    fn two_layer_ice_buffering_preserves_pre_session_across_accept_and_flushes_in_order() {
        let alice = pk(0xaa);
        let bob = pk(0xbb);
        let carol = pk(0xcc);
        let mut engine = CallEngineState::default();
        let c = ctx(&bob);

        // 1. ICE arrives BEFORE the Offer (while Idle) -> Layer 1 pre_session_ice.
        let acts = engine.on_incoming_envelope(
            envelope(
                &alice,
                &bob,
                "ev-ice-1",
                CallSignal::IceCandidate {
                    call_id: "call-1".to_string(),
                    candidate: sample_ice(1),
                },
            ),
            &c,
        );
        assert!(acts.is_empty());
        assert_eq!(
            engine
                .pre_session_ice
                .get(&("call-1".to_string(), alice.clone()))
                .map(Vec::len),
            Some(1)
        );

        // 2. Group Offer arrives -> IncomingCall (Layer 1 stays intact).
        let acts = engine.on_incoming_envelope(
            envelope(
                &alice,
                &bob,
                "ev-offer",
                CallSignal::Offer {
                    call_id: "call-1".to_string(),
                    call_type: CallType::Video,
                    sdp: "v=0\r\ns=alice\r\n".to_string(),
                    recipients: vec![bob.clone(), carol.clone()],
                    group_id: Some("grp-1".to_string()),
                },
            ),
            &c,
        );
        assert_eq!(engine.state.phase, CallPhase::IncomingCall);
        assert!(acts
            .iter()
            .any(|a| matches!(a, EngineAction::NotifyNativeRinging { .. })));

        // 3. Second ICE from Alice AND early ICE from Carol arrive while ringing -> Layer 1.
        engine.on_incoming_envelope(
            envelope(
                &alice,
                &bob,
                "ev-ice-2",
                CallSignal::IceCandidate {
                    call_id: "call-1".to_string(),
                    candidate: sample_ice(2),
                },
            ),
            &c,
        );
        engine.on_incoming_envelope(
            envelope(
                &carol,
                &bob,
                "ev-ice-carol",
                CallSignal::IceCandidate {
                    call_id: "call-1".to_string(),
                    candidate: sample_ice(9),
                },
            ),
            &c,
        );

        // 4. Bob accepts -> Connecting. Alice's Layer 1 moves to Layer 2; Carol's stays in Layer 1!
        let plan = engine.prepare_accept_incoming(&bob).expect("accept plan");
        assert_eq!(engine.state.phase, CallPhase::Connecting);
        assert_eq!(plan.caller_pubkey, alice);
        assert_eq!(
            engine
                .pre_session_ice
                .get(&("call-1".to_string(), carol.clone()))
                .map(Vec::len),
            Some(1),
            "accepting must NEVER clear unrelated peer pre_session_ice"
        );

        // 5. Third ICE from Alice arrives while Connecting before remote desc is set -> Layer 2.
        let acts = engine.on_incoming_envelope(
            envelope(
                &alice,
                &bob,
                "ev-ice-3",
                CallSignal::IceCandidate {
                    call_id: "call-1".to_string(),
                    candidate: sample_ice(3),
                },
            ),
            &c,
        );
        assert!(acts.is_empty());

        // 6. Remote desc set for Alice -> drains all 3 candidates in exact chronological order!
        let drained = engine.mark_remote_desc_set_and_drain_ice("call-1", &alice);
        assert_eq!(drained, vec![sample_ice(1), sample_ice(2), sample_ice(3)]);

        // 7. Fourth ICE from Alice after remote_desc_set -> delivered immediately!
        let acts = engine.on_incoming_envelope(
            envelope(
                &alice,
                &bob,
                "ev-ice-4",
                CallSignal::IceCandidate {
                    call_id: "call-1".to_string(),
                    candidate: sample_ice(4),
                },
            ),
            &c,
        );
        assert_eq!(
            acts,
            vec![EngineAction::AddRemoteIceCandidate {
                peer_pubkey: alice,
                candidate: sample_ice(4),
            }]
        );

        // 8. Later, Carol's remote desc is set -> Carol's pre-session ICE drains cleanly!
        let drained_carol = engine.mark_remote_desc_set_and_drain_ice("call-1", &carol);
        assert_eq!(drained_carol, vec![sample_ice(9)]);
    }

    #[test]
    fn opposite_glare_rules_initial_mesh_vs_mid_call_renegotiation() {
        let caller = pk(0x01);
        let lower = pk(0x11);
        let higher = pk(0xbb);

        // Initial callee-to-callee mesh: LOWER initiates toward HIGHER; HIGHER stays passive.
        let mut lower_engine = CallEngineState::default();
        lower_engine.on_incoming_envelope(
            envelope(
                &caller,
                &lower,
                "ev-o1",
                CallSignal::Offer {
                    call_id: "grp-call".to_string(),
                    call_type: CallType::Voice,
                    sdp: "v=0\r\n".to_string(),
                    recipients: vec![lower.clone(), higher.clone()],
                    group_id: Some("g".to_string()),
                },
            ),
            &ctx(&lower),
        );
        let lower_plan = lower_engine.prepare_accept_incoming(&lower).unwrap();
        assert_eq!(
            lower_plan.initial_mesh_targets,
            vec![higher.clone()],
            "lower pubkey must initiate initial callee-to-callee mesh"
        );

        let mut higher_engine = CallEngineState::default();
        higher_engine.on_incoming_envelope(
            envelope(
                &caller,
                &higher,
                "ev-o2",
                CallSignal::Offer {
                    call_id: "grp-call".to_string(),
                    call_type: CallType::Voice,
                    sdp: "v=0\r\n".to_string(),
                    recipients: vec![lower.clone(), higher.clone()],
                    group_id: Some("g".to_string()),
                },
            ),
            &ctx(&higher),
        );
        let higher_plan = higher_engine.prepare_accept_incoming(&higher).unwrap();
        assert!(
            higher_plan.initial_mesh_targets.is_empty(),
            "higher pubkey must remain passive on initial callee-to-callee mesh"
        );

        // Mid-call 25055 renegotiation glare: HIGHER wins; LOWER rolls back and answers!
        lower_engine.state.phase = CallPhase::Connected;
        lower_engine.making_offer.insert(higher.clone());
        let lower_glare_actions = lower_engine.on_incoming_envelope(
            envelope(
                &higher,
                &lower,
                "ev-reneg-from-high",
                CallSignal::Renegotiate {
                    call_id: "grp-call".to_string(),
                    sdp: "v=0\r\ns=high-reneg\r\n".to_string(),
                    sdp_type: "offer".to_string(),
                },
            ),
            &ctx(&lower),
        );
        assert_eq!(
            lower_glare_actions,
            vec![
                EngineAction::RollbackLocalDescription {
                    peer_pubkey: higher.clone(),
                },
                EngineAction::ApplyRenegotiate {
                    call_id: "grp-call".to_string(),
                    peer_pubkey: higher.clone(),
                    remote_sdp: "v=0\r\ns=high-reneg\r\n".to_string(),
                    sdp_type: "offer".to_string(),
                    polite: true,
                },
            ],
            "lower pubkey losing renegotiation glare must roll back before applying remote offer"
        );
        assert!(!lower_engine.making_offer.contains(&higher));

        higher_engine.state.phase = CallPhase::Connected;
        higher_engine.making_offer.insert(lower.clone());
        let higher_glare_actions = higher_engine.on_incoming_envelope(
            envelope(
                &lower,
                &higher,
                "ev-reneg-from-low",
                CallSignal::Renegotiate {
                    call_id: "grp-call".to_string(),
                    sdp: "v=0\r\ns=low-reneg\r\n".to_string(),
                    sdp_type: "offer".to_string(),
                },
            ),
            &ctx(&higher),
        );
        assert!(
            higher_glare_actions.is_empty(),
            "higher pubkey winning renegotiation glare must ignore lower peer's colliding offer"
        );
        assert!(higher_engine.making_offer.contains(&lower));

        // Even before Rust observes `making_offer` (within the 50ms bridge poll window),
        // `ApplyRenegotiate` carries `polite = false` for the higher pubkey so JS glare
        // resolution ignores colliding offers atomically (P2-02).
        higher_engine.making_offer.remove(&lower);
        let higher_impolite_actions = higher_engine.on_incoming_envelope(
            envelope(
                &lower,
                &higher,
                "ev-reneg-impolite",
                CallSignal::Renegotiate {
                    call_id: "grp-call".to_string(),
                    sdp: "v=0\r\ns=low-reneg-2\r\n".to_string(),
                    sdp_type: "offer".to_string(),
                },
            ),
            &ctx(&higher),
        );
        assert_eq!(
            higher_impolite_actions,
            vec![EngineAction::ApplyRenegotiate {
                call_id: "grp-call".to_string(),
                peer_pubkey: lower,
                remote_sdp: "v=0\r\ns=low-reneg-2\r\n".to_string(),
                sdp_type: "offer".to_string(),
                polite: false,
            }]
        );
    }

    #[test]
    fn mid_call_invitee_expansion_connected_callee_initiates_and_invitee_answers_passively() {
        let host = pk(0x01);
        let existing_high = pk(0xee);
        let invitee_low = pk(0x02);

        // Existing Connected callee (even with HIGHER pubkey!) initiates toward newly invited peer.
        let mut existing_engine = CallEngineState::default();
        existing_engine
            .begin_outgoing(OutgoingCallParams {
                call_id: "call-mid".to_string(),
                local_pk: existing_high.clone(),
                peer_pubkeys: vec![host.clone()],
                call_type: CallType::Video,
                now_secs: BASE_NOW,
                force_relay_only: false,
                proxy_warning_active: false,
            })
            .unwrap();
        existing_engine.state.phase = CallPhase::Connected;

        let actions = existing_engine
            .invite_peers_from_connected(&existing_high, std::slice::from_ref(&invitee_low));
        assert_eq!(actions.len(), 1);
        assert!(matches!(
            &actions[0],
            EngineAction::InitiateMeshOffer { peer_pubkey, .. } if peer_pubkey == &invitee_low
        ));

        // New invitee receives host's Offer, then existing_high's mesh Offer while still ringing:
        // on accept, invitee answers BOTH passively and initiates ZERO duplicate offers.
        let mut invitee_engine = CallEngineState::default();
        let invitee_ctx = ctx(&invitee_low);
        invitee_engine.on_incoming_envelope(
            envelope(
                &host,
                &invitee_low,
                "ev-host-offer",
                CallSignal::Offer {
                    call_id: "call-mid".to_string(),
                    call_type: CallType::Video,
                    sdp: "v=0\r\ns=host\r\n".to_string(),
                    recipients: vec![existing_high.clone(), invitee_low.clone()],
                    group_id: Some("call-mid".to_string()),
                },
            ),
            &invitee_ctx,
        );
        invitee_engine.on_incoming_envelope(
            envelope(
                &existing_high,
                &invitee_low,
                "ev-existing-offer",
                CallSignal::Offer {
                    call_id: "call-mid".to_string(),
                    call_type: CallType::Video,
                    sdp: "v=0\r\ns=existing\r\n".to_string(),
                    recipients: vec![host, invitee_low.clone()],
                    group_id: Some("call-mid".to_string()),
                },
            ),
            &invitee_ctx,
        );
        let plan = invitee_engine
            .prepare_accept_incoming(&invitee_low)
            .unwrap();
        assert_eq!(
            plan.pending_mesh_offers,
            vec![(existing_high, "v=0\r\ns=existing\r\n".to_string())]
        );
        assert!(
            plan.initial_mesh_targets.is_empty(),
            "invitee must not initiate duplicate offer to a connected peer that already offered"
        );
    }

    #[test]
    fn self_event_multi_device_handling() {
        let local = pk(0x42);
        let caller = pk(0x99);
        let c = ctx(&local);

        let mut engine = CallEngineState::default();
        engine.on_incoming_envelope(
            envelope(
                &caller,
                &local,
                "ev-ring",
                CallSignal::Offer {
                    call_id: "call-md-1".to_string(),
                    call_type: CallType::Voice,
                    sdp: "v=0\r\n".to_string(),
                    recipients: vec![local.clone()],
                    group_id: None,
                },
            ),
            &c,
        );
        assert_eq!(engine.state.phase, CallPhase::IncomingCall);

        // Self-ICE and Self-Hangup dropped unconditionally.
        let ice_acts = engine.on_incoming_envelope(
            envelope(
                &local,
                &caller,
                "ev-self-ice",
                CallSignal::IceCandidate {
                    call_id: "call-md-1".to_string(),
                    candidate: sample_ice(7),
                },
            ),
            &c,
        );
        assert!(ice_acts.is_empty());
        assert!(engine.pre_session_ice.is_empty());

        let hangup_acts = engine.on_incoming_envelope(
            envelope(
                &local,
                &caller,
                "ev-self-hangup",
                CallSignal::Hangup {
                    call_id: "call-md-1".to_string(),
                    reason: None,
                },
            ),
            &c,
        );
        assert!(hangup_acts.is_empty());
        assert_eq!(engine.state.phase, CallPhase::IncomingCall);

        // Self-Answer while IncomingCall cancels ringing locally and records call_id completed!
        let ans_acts = engine.on_incoming_envelope(
            envelope(
                &local,
                &caller,
                "ev-self-ans",
                CallSignal::Answer {
                    call_id: "call-md-1".to_string(),
                    sdp: "v=0\r\ns=other-device\r\n".to_string(),
                },
            ),
            &c,
        );
        assert_eq!(engine.state.phase, CallPhase::Idle);
        assert_eq!(ans_acts, vec![EngineAction::NotifyNativeEnded]);

        // Replayed Offer for the same call_id MUST NOT re-ring!
        let replay_acts = engine.on_incoming_envelope(
            envelope(
                &caller,
                &local,
                "ev-ring-replay",
                CallSignal::Offer {
                    call_id: "call-md-1".to_string(),
                    call_type: CallType::Voice,
                    sdp: "v=0\r\n".to_string(),
                    recipients: vec![local.clone()],
                    group_id: None,
                },
            ),
            &c,
        );
        assert!(replay_acts.is_empty());
        assert_eq!(engine.state.phase, CallPhase::Idle);

        // Self-Reject while IncomingCall also cancels ringing locally.
        engine.on_incoming_envelope(
            envelope(
                &caller,
                &local,
                "ev-ring-2",
                CallSignal::Offer {
                    call_id: "call-md-2".to_string(),
                    call_type: CallType::Voice,
                    sdp: "v=0\r\n".to_string(),
                    recipients: vec![local.clone()],
                    group_id: None,
                },
            ),
            &c,
        );
        assert_eq!(engine.state.phase, CallPhase::IncomingCall);
        engine.on_incoming_envelope(
            envelope(
                &local,
                &caller,
                "ev-self-reject",
                CallSignal::Reject {
                    call_id: "call-md-2".to_string(),
                    reason: Some("declined".to_string()),
                },
            ),
            &c,
        );
        assert_eq!(engine.state.phase, CallPhase::Idle);

        // Self-Answer/Reject ignored when already Connected or Offering!
        engine
            .begin_outgoing(OutgoingCallParams {
                call_id: "call-md-3".to_string(),
                local_pk: local.clone(),
                peer_pubkeys: vec![caller.clone()],
                call_type: CallType::Voice,
                now_secs: BASE_NOW,
                force_relay_only: false,
                proxy_warning_active: false,
            })
            .unwrap();
        engine.state.phase = CallPhase::Connected;
        engine.on_incoming_envelope(
            envelope(
                &local,
                &caller,
                "ev-self-ans-conn",
                CallSignal::Answer {
                    call_id: "call-md-3".to_string(),
                    sdp: "v=0\r\n".to_string(),
                },
            ),
            &c,
        );
        engine.on_incoming_envelope(
            envelope(
                &local,
                &caller,
                "ev-self-rej-conn",
                CallSignal::Reject {
                    call_id: "call-md-3".to_string(),
                    reason: None,
                },
            ),
            &c,
        );
        assert_eq!(engine.state.phase, CallPhase::Connected);
    }

    #[test]
    fn auto_busy_rejects_second_call_without_disturbing_active_call() {
        let local = pk(0x10);
        let peer1 = pk(0x20);
        let peer2 = pk(0x30);
        let mut engine = CallEngineState::default();
        engine
            .begin_outgoing(OutgoingCallParams {
                call_id: "call-active".to_string(),
                local_pk: local.clone(),
                peer_pubkeys: vec![peer1],
                call_type: CallType::Voice,
                now_secs: BASE_NOW,
                force_relay_only: false,
                proxy_warning_active: false,
            })
            .unwrap();

        let actions = engine.on_incoming_envelope(
            envelope(
                &peer2,
                &local,
                "ev-busy-offer",
                CallSignal::Offer {
                    call_id: "call-second".to_string(),
                    call_type: CallType::Video,
                    sdp: "v=0\r\n".to_string(),
                    recipients: vec![local.clone()],
                    group_id: None,
                },
            ),
            &ctx(&local),
        );
        assert_eq!(engine.state.phase, CallPhase::Offering);
        assert_eq!(engine.state.call_id.as_deref(), Some("call-active"));
        assert_eq!(
            actions,
            vec![EngineAction::SendSignal {
                to_peers: vec![peer2.clone()],
                all_recipients: vec![peer2],
                signal: CallSignal::Reject {
                    call_id: "call-second".to_string(),
                    reason: Some("busy".to_string()),
                },
            }]
        );
    }

    #[test]
    fn caller_allowlist_and_proxy_warning_policies() {
        let local = pk(0x50);
        let stranger = pk(0x60);

        // FollowingOnly drops known non-follow
        let mut engine = CallEngineState::default();
        let c_follow = IncomingContext {
            local_pk: local.clone(),
            now_secs: BASE_NOW,
            allowlist: CallAllowlist::FollowingOnly,
            is_known_contact: true,
            is_following: false,
            force_relay_only: false,
            proxy_warning_active: true,
        };
        let acts = engine.on_incoming_envelope(
            envelope(
                &stranger,
                &local,
                "ev-a1",
                CallSignal::Offer {
                    call_id: "c-allow-1".to_string(),
                    call_type: CallType::Voice,
                    sdp: "v=0\r\n".to_string(),
                    recipients: vec![local.clone()],
                    group_id: None,
                },
            ),
            &c_follow,
        );
        assert!(acts.is_empty());
        assert_eq!(engine.state.phase, CallPhase::Idle);

        // KnownContacts permits known non-follow and propagates proxy warning / relay_only flags.
        let c_known = IncomingContext {
            allowlist: CallAllowlist::KnownContacts,
            ..c_follow
        };
        engine.on_incoming_envelope(
            envelope(
                &stranger,
                &local,
                "ev-a2",
                CallSignal::Offer {
                    call_id: "c-allow-2".to_string(),
                    call_type: CallType::Voice,
                    sdp: "v=0\r\n".to_string(),
                    recipients: vec![local.clone()],
                    group_id: None,
                },
            ),
            &c_known,
        );
        assert_eq!(engine.state.phase, CallPhase::IncomingCall);
        assert!(engine.state.proxy_warning_active);
        assert!(!engine.state.ice_transport_relay_only);
    }

    #[test]
    fn stale_timeout_generation_never_kills_newer_call() {
        let local = pk(0x70);
        let peer = pk(0x80);
        let mut engine = CallEngineState::default();
        let gen1 = engine
            .begin_outgoing(OutgoingCallParams {
                call_id: "call-1".to_string(),
                local_pk: local.clone(),
                peer_pubkeys: vec![peer.clone()],
                call_type: CallType::Voice,
                now_secs: BASE_NOW,
                force_relay_only: false,
                proxy_warning_active: false,
            })
            .unwrap();
        let mut ignored = Vec::new();
        engine.transition_to_ended(Some("local_hangup".to_string()), &mut ignored);

        let gen2 = engine
            .begin_outgoing(OutgoingCallParams {
                call_id: "call-2".to_string(),
                local_pk: local,
                peer_pubkeys: vec![peer],
                call_type: CallType::Voice,
                now_secs: BASE_NOW + 5,
                force_relay_only: true,
                proxy_warning_active: false,
            })
            .unwrap();
        assert_ne!(gen1, gen2);

        // Stale gen1 ring timeout must be ignored.
        assert!(engine.on_ring_timeout(gen1, "call-1").is_empty());
        assert_eq!(engine.state.phase, CallPhase::Offering);
        assert_eq!(engine.state.call_id.as_deref(), Some("call-2"));

        // Matching gen2 ring timeout ends call-2 cleanly.
        let timeout_acts = engine.on_ring_timeout(gen2, "call-2");
        assert!(!timeout_acts.is_empty());
        assert_eq!(engine.state.phase, CallPhase::Ended);
        assert_eq!(engine.state.end_reason.as_deref(), Some("timeout"));
    }

    #[test]
    fn p0_21_rejects_stranger_offer_injection_and_spoofed_active_call_signals() {
        let local = pk(0x11);
        let authorized_peer = pk(0x22);
        let stranger = pk(0x33);
        let decoy_peer = pk(0x44);

        let mut engine = CallEngineState::default();
        engine
            .begin_outgoing(OutgoingCallParams {
                call_id: "call-sec-1".to_string(),
                local_pk: local.clone(),
                peer_pubkeys: vec![authorized_peer.clone()],
                call_type: CallType::Video,
                now_secs: BASE_NOW,
                force_relay_only: false,
                proxy_warning_active: false,
            })
            .unwrap();
        engine.state.phase = CallPhase::Connected;
        engine.state.peers[0].connection_state = "connected".to_string();
        engine.remote_desc_set.insert(authorized_peer.clone());

        let c = ctx(&local);

        // 1. Stranger same-call_id Offer must be rejected (no AcceptMeshOfferAndAnswer,
        //    no peer insertion, no invite_peers_from_connected expansion).
        let offer_acts = engine.on_incoming_envelope(
            envelope(
                &stranger,
                &local,
                "ev-stranger-offer",
                CallSignal::Offer {
                    call_id: "call-sec-1".to_string(),
                    call_type: CallType::Video,
                    sdp: "v=0\r\ns=evil\r\n".to_string(),
                    recipients: vec![local.clone(), decoy_peer],
                    group_id: Some("call-sec-1".to_string()),
                },
            ),
            &c,
        );
        assert!(offer_acts.is_empty());
        assert_eq!(engine.state.peers.len(), 1);
        assert_eq!(engine.state.peers[0].pubkey, authorized_peer);

        // 2. Stranger Answer must be rejected.
        let ans_acts = engine.on_incoming_envelope(
            envelope(
                &stranger,
                &local,
                "ev-stranger-ans",
                CallSignal::Answer {
                    call_id: "call-sec-1".to_string(),
                    sdp: "v=0\r\ns=evil-ans\r\n".to_string(),
                },
            ),
            &c,
        );
        assert!(ans_acts.is_empty());
        assert_eq!(engine.state.peers.len(), 1);

        // 3. Stranger IceCandidate for active call_id must be rejected.
        let ice_acts = engine.on_incoming_envelope(
            envelope(
                &stranger,
                &local,
                "ev-stranger-ice",
                CallSignal::IceCandidate {
                    call_id: "call-sec-1".to_string(),
                    candidate: sample_ice(8),
                },
            ),
            &c,
        );
        assert!(ice_acts.is_empty());
        assert!(!engine.peer_pending_ice.contains_key(&stranger));
        assert!(!engine
            .pre_session_ice
            .contains_key(&("call-sec-1".to_string(), stranger.clone())));

        // 4. Stranger Renegotiate must be rejected.
        let reneg_acts = engine.on_incoming_envelope(
            envelope(
                &stranger,
                &local,
                "ev-stranger-reneg",
                CallSignal::Renegotiate {
                    call_id: "call-sec-1".to_string(),
                    sdp: "v=0\r\ns=evil-reneg\r\n".to_string(),
                    sdp_type: "offer".to_string(),
                },
            ),
            &c,
        );
        assert!(reneg_acts.is_empty());

        // 5. Spoofed Hangup and Reject from stranger must NOT terminate the active call!
        let hangup_acts = engine.on_incoming_envelope(
            envelope(
                &stranger,
                &local,
                "ev-stranger-hangup",
                CallSignal::Hangup {
                    call_id: "call-sec-1".to_string(),
                    reason: Some("spoofed".to_string()),
                },
            ),
            &c,
        );
        assert!(hangup_acts.is_empty());
        assert_eq!(engine.state.phase, CallPhase::Connected);

        let reject_acts = engine.on_incoming_envelope(
            envelope(
                &stranger,
                &local,
                "ev-stranger-reject",
                CallSignal::Reject {
                    call_id: "call-sec-1".to_string(),
                    reason: Some("spoofed".to_string()),
                },
            ),
            &c,
        );
        assert!(reject_acts.is_empty());
        assert_eq!(engine.state.phase, CallPhase::Connected);

        // 6. Forwarded Hangup from authorized_peer addressed ONLY to another user (not local)
        //    must also be rejected by inner recipient binding!
        let forwarded_hangup = engine.on_incoming_envelope(
            envelope_with_recipients(
                &authorized_peer,
                vec![stranger],
                "ev-forwarded-hangup",
                CallSignal::Hangup {
                    call_id: "call-sec-1".to_string(),
                    reason: Some("forwarded".to_string()),
                },
            ),
            &c,
        );
        assert!(forwarded_hangup.is_empty());
        assert_eq!(engine.state.phase, CallPhase::Connected);
    }

    #[test]
    fn w2_p1_01_disallowed_stranger_gets_no_busy_presence_oracle() {
        let local = pk(0x10);
        let active_peer = pk(0x20);
        let stranger = pk(0x30);
        let mut engine = CallEngineState::default();
        engine
            .begin_outgoing(OutgoingCallParams {
                call_id: "call-active".to_string(),
                local_pk: local.clone(),
                peer_pubkeys: vec![active_peer],
                call_type: CallType::Voice,
                now_secs: BASE_NOW,
                force_relay_only: false,
                proxy_warning_active: false,
            })
            .unwrap();
        engine.state.phase = CallPhase::Connected;

        let restricted_ctx = IncomingContext {
            local_pk: local.clone(),
            now_secs: BASE_NOW,
            allowlist: CallAllowlist::FollowingOnly,
            is_known_contact: false,
            is_following: false,
            force_relay_only: false,
            proxy_warning_active: false,
        };
        let acts = engine.on_incoming_envelope(
            envelope(
                &stranger,
                &local,
                "ev-probe-busy",
                CallSignal::Offer {
                    call_id: "call-probe".to_string(),
                    call_type: CallType::Voice,
                    sdp: "v=0\r\n".to_string(),
                    recipients: vec![local.clone()],
                    group_id: None,
                },
            ),
            &restricted_ctx,
        );
        assert!(
            acts.is_empty(),
            "disallowed stranger must receive zero actions (no busy reject presence oracle)"
        );
        assert_eq!(engine.state.phase, CallPhase::Connected);
    }

    #[test]
    fn w2_p1_02_ice_restarting_preserves_call_until_terminal_failure() {
        let local = pk(0x12);
        let peer = pk(0x34);
        let mut engine = CallEngineState::default();
        engine
            .begin_outgoing(OutgoingCallParams {
                call_id: "call-ice-restart".to_string(),
                local_pk: local,
                peer_pubkeys: vec![peer.clone()],
                call_type: CallType::Voice,
                now_secs: BASE_NOW,
                force_relay_only: false,
                proxy_warning_active: false,
            })
            .unwrap();
        engine.on_bridge_event(
            WebRtcBridgeEvent::ConnectionState {
                peer_pubkey: peer.clone(),
                state: "connected".to_string(),
            },
            BASE_NOW + 1,
        );
        assert_eq!(engine.state.phase, CallPhase::Connected);

        // First ICE failure triggers JS ICE restart and emits "restarting" — call MUST stay alive!
        let restart_acts = engine.on_bridge_event(
            WebRtcBridgeEvent::ConnectionState {
                peer_pubkey: peer.clone(),
                state: "restarting".to_string(),
            },
            BASE_NOW + 5,
        );
        assert!(restart_acts.is_empty());
        assert_eq!(engine.state.phase, CallPhase::Connected);
        assert_eq!(engine.state.peers[0].connection_state, "restarting");

        // Recovery to "connected" keeps the call alive.
        let recov_acts = engine.on_bridge_event(
            WebRtcBridgeEvent::ConnectionState {
                peer_pubkey: peer.clone(),
                state: "connected".to_string(),
            },
            BASE_NOW + 7,
        );
        assert!(recov_acts.is_empty());
        assert_eq!(engine.state.phase, CallPhase::Connected);
        assert_eq!(engine.state.peers[0].connection_state, "connected");

        // Terminal "failed" after ICE restart exhaustion cleanly ends the call.
        let fail_acts = engine.on_bridge_event(
            WebRtcBridgeEvent::ConnectionState {
                peer_pubkey: peer,
                state: "failed".to_string(),
            },
            BASE_NOW + 20,
        );
        assert!(fail_acts.iter().any(|a| matches!(a, EngineAction::TeardownAll)));
        assert_eq!(engine.state.phase, CallPhase::Ended);
        assert_eq!(engine.state.end_reason.as_deref(), Some("connection_failed"));
    }

    #[test]
    fn nip_ac_canonical_25051_renegotiation_answer_clears_making_offer_without_regressing_connected()
    {
        let local = pk(0xaa);
        let peer = pk(0xbb);
        let mut engine = CallEngineState::default();
        engine
            .begin_outgoing(OutgoingCallParams {
                call_id: "call-reneg-interop".to_string(),
                local_pk: local.clone(),
                peer_pubkeys: vec![peer.clone()],
                call_type: CallType::Video,
                now_secs: BASE_NOW,
                force_relay_only: false,
                proxy_warning_active: false,
            })
            .unwrap();
        engine.state.phase = CallPhase::Connected;
        engine.state.peers[0].connection_state = "connected".to_string();
        engine.making_offer.insert(peer.clone());

        let acts = engine.on_incoming_envelope(
            envelope(
                &peer,
                &local,
                "ev-25051-reneg-ans",
                CallSignal::Answer {
                    call_id: "call-reneg-interop".to_string(),
                    sdp: "v=0\r\ns=reneg-answer\r\n".to_string(),
                },
            ),
            &ctx(&local),
        );
        assert!(!engine.making_offer.contains(&peer));
        assert_eq!(engine.state.phase, CallPhase::Connected);
        assert_eq!(
            engine.state.peers[0].connection_state, "connected",
            "canonical kind:25051 renegotiation answer must not regress connected state to connecting"
        );
        assert_eq!(
            acts,
            vec![EngineAction::ApplyRemoteAnswer {
                call_id: "call-reneg-interop".to_string(),
                peer_pubkey: peer,
                remote_sdp: "v=0\r\ns=reneg-answer\r\n".to_string(),
            }]
        );
    }

    #[test]
    fn w2_p1_03_abort_if_generation_and_phase01_dismiss_ended_and_screen_share_state() {
        let local = pk(0x21);
        let peer = pk(0x43);
        let mut engine = CallEngineState::default();

        let gen1 = engine
            .begin_outgoing(OutgoingCallParams {
                call_id: "call-g1".to_string(),
                local_pk: local.clone(),
                peer_pubkeys: vec![peer.clone()],
                call_type: CallType::Video,
                now_secs: BASE_NOW,
                force_relay_only: false,
                proxy_warning_active: false,
            })
            .unwrap();

        // P2-01: ScreenShareState bridge event updates is_screen_sharing when native stop bar fires.
        engine.state.is_screen_sharing = true;
        engine.on_bridge_event(
            WebRtcBridgeEvent::ScreenShareState { active: false },
            BASE_NOW + 2,
        );
        assert!(!engine.state.is_screen_sharing);

        // Phase 0.1: dismiss_ended does nothing while not Ended.
        assert!(!engine.dismiss_ended());
        assert_eq!(engine.state.phase, CallPhase::Offering);

        // Matching gen1 abort transitions to Ended.
        let aborted = engine.abort_if_generation(gen1, "media_error");
        assert!(aborted.is_some());
        assert_eq!(engine.state.phase, CallPhase::Ended);

        // Phase 0.1: dismiss_ended immediately clears Ended -> Idle.
        assert!(engine.dismiss_ended());
        assert_eq!(engine.state.phase, CallPhase::Idle);

        // Start a newer call (gen2); stale gen1 abort must NOT touch gen2!
        let gen2 = engine
            .begin_outgoing(OutgoingCallParams {
                call_id: "call-g2".to_string(),
                local_pk: local,
                peer_pubkeys: vec![peer],
                call_type: CallType::Voice,
                now_secs: BASE_NOW + 10,
                force_relay_only: false,
                proxy_warning_active: false,
            })
            .unwrap();
        assert_ne!(gen1, gen2);
        assert!(engine.abort_if_generation(gen1, "late_error").is_none());
        assert_eq!(engine.state.phase, CallPhase::Offering);
        assert_eq!(engine.state.call_id.as_deref(), Some("call-g2"));
    }

    #[test]
    fn p2_03_remote_delivery_evaluated_separately_from_self_copy() {
        // Remote failed while self-copy succeeded -> MUST fail!
        let err = evaluate_signal_delivery(&[
            (false, Err("caller relay down".to_string())),
            (true, Ok(())),
        ])
        .expect_err("self-copy success must never mask failed remote delivery");
        assert!(err.contains("caller relay down"), "{err}");

        // Remote succeeded while self-copy failed -> MUST succeed!
        assert!(evaluate_signal_delivery(&[
            (false, Ok(())),
            (true, Err("own inbox unreachable".to_string())),
        ])
        .is_ok());

        // Multi-peer: at least one remote peer delivered -> succeeds.
        assert!(evaluate_signal_delivery(&[
            (false, Err("peer 1 failed".to_string())),
            (false, Ok(())),
        ])
        .is_ok());
    }

    #[test]
    fn p0_25_privacy_lock_blocks_call_accept_fail_closed() {
        assert!(check_privacy_lock_for_accept(true, false).is_err());
        assert!(check_privacy_lock_for_accept(false, true).is_err());
        assert!(check_privacy_lock_for_accept(true, true).is_err());
        assert!(check_privacy_lock_for_accept(false, false).is_ok());
    }

    #[test]
    fn call_history_entry_classification_duration_and_bound() {
        let local = "11".repeat(32);
        let peer = "22".repeat(32);

        // Outgoing connected call ended by local hangup computes exact duration.
        let mut connected_out = ActiveCallState {
            phase: CallPhase::Connected,
            call_id: Some("c-1".to_string()),
            call_type: Some(CallType::Video),
            peers: vec![CallPeerState {
                pubkey: peer.clone(),
                connection_state: "connected".to_string(),
                has_remote_video: true,
                is_muted: false,
            }],
            caller_pubkey: Some(local.clone()),
            started_at_secs: Some(1_700_000_000),
            connected_at_secs: Some(1_700_000_008),
            ..ActiveCallState::default()
        };
        let e1 = build_call_history_entry(&local, &connected_out, Some("local_hangup"), 1_700_000_128)
            .expect("history entry");
        assert_eq!(e1.direction, CallDirection::Outgoing);
        assert_eq!(e1.outcome, CallOutcome::Ended);
        assert_eq!(e1.duration_secs, 120);
        assert_eq!(e1.call_type, CallType::Video);

        // Incoming missed call has 0s duration and Missed outcome.
        connected_out.caller_pubkey = Some(peer.clone());
        connected_out.connected_at_secs = None;
        connected_out.call_id = Some("c-2".to_string());
        let e2 = build_call_history_entry(&local, &connected_out, Some("missed"), 1_700_000_045)
            .expect("missed entry");
        assert_eq!(e2.direction, CallDirection::Incoming);
        assert_eq!(e2.outcome, CallOutcome::Missed);
        assert_eq!(e2.duration_secs, 0);

        // Incoming rejected call has Rejected outcome.
        connected_out.call_id = Some("c-3".to_string());
        let e3 = build_call_history_entry(&local, &connected_out, Some("declined"), 1_700_000_050)
            .expect("rejected entry");
        assert_eq!(e3.outcome, CallOutcome::Rejected);

        // Merging deduplicates call_id and bounds list strictly to MAX_CALL_HISTORY_ENTRIES (100).
        let mut list = Vec::new();
        for i in 0..(MAX_CALL_HISTORY_ENTRIES + 15) {
            list = merge_call_history_entry(
                list,
                CallHistoryEntry {
                    call_id: format!("call-{i}"),
                    peer_pubkey: peer.clone(),
                    peer_pubkeys: vec![peer.clone()],
                    call_type: CallType::Voice,
                    direction: CallDirection::Outgoing,
                    outcome: CallOutcome::Answered,
                    started_at: 1_700_000_000 + i as u64,
                    duration_secs: 10,
                },
            );
        }
        assert_eq!(list.len(), MAX_CALL_HISTORY_ENTRIES);
        assert_eq!(list[0].call_id, format!("call-{}", MAX_CALL_HISTORY_ENTRIES + 14));

        // Re-inserting an existing call_id updates in place without duplicating.
        let mut updated = list[0].clone();
        updated.duration_secs = 99;
        list = merge_call_history_entry(list, updated);
        assert_eq!(list.len(), MAX_CALL_HISTORY_ENTRIES);
        assert_eq!(list[0].duration_secs, 99);
    }
}
