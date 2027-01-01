//! NIP-AC WebRTC Audio & Video Call State Machine & Signaling Store.
//!
//! Manages active call lifecycle (`Idle` -> `Offering` / `IncomingCall` ->
//! `Connecting` -> `Connected` -> `Ended` -> `Idle`), two-layer ICE candidate
//! buffering, asymmetric group mesh & renegotiation glare tie-breaking,
//! multi-device self-event deduplication, caller allowlist filtering, proxy
//! leak warnings, and ephemeral `kind:21059` Nostr signaling delivery.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use nostr::event::{Event, FinalizeEvent, FinalizeUnsignedEvent, Kind};
use nostr::filter::Filter;
use nostr::key::PublicKey;
use nostrblue_platform::webrtc::{self, IceServerConfig, WebRtcBridgeEvent};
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
        self.state = ActiveCallState {
            selected_audio_device: audio,
            selected_video_device: video,
            ..ActiveCallState::default()
        };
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
        self.session_gen = self.session_gen.wrapping_add(1);
        let is_group = peer_pubkeys.len() > 1;
        if is_group {
            self.group_id = Some(call_id.clone());
        }
        let audio = self.state.selected_audio_device.clone();
        let video = self.state.selected_video_device.clone();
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
        let is_self = !local_pk.is_empty() && sender_pk == local_pk;

        // Multi-device self-event handling:
        // - Drop self-ICE (25052) and self-Hangup (25053) unconditionally.
        // - Do NOT drop self-Answer (25051) or self-Reject (25054) at ingress:
        //   when ringing on this device for the same call_id, cancel ringing locally
        //   and mark the call_id completed so stale retransmissions never re-ring.
        if is_self {
            match envelope.signal {
                CallSignal::IceCandidate { .. } | CallSignal::Hangup { .. } => {
                    return actions;
                }
                CallSignal::Answer { call_id, .. } | CallSignal::Reject { call_id, .. } => {
                    if self.state.phase == CallPhase::IncomingCall
                        && self.state.call_id.as_deref() == Some(call_id.as_str())
                    {
                        self.mark_call_completed(&call_id);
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

                // Same active call_id: group mesh peer offer (initial callee-to-callee
                // mesh or mid-call invitee expansion).
                if active_call_id == Some(call_id.as_str()) {
                    match self.state.phase {
                        CallPhase::IncomingCall => {
                            // Another connected peer already sent us an offer while we are
                            // still ringing; queue it to answer immediately on accept.
                            self.ensure_peer(&sender_pk, "ringing");
                            self.pending_mesh_offers.insert(sender_pk.clone(), sdp);
                            if !self.pending_incoming_participants.contains(&sender_pk) {
                                self.pending_incoming_participants.push(sender_pk);
                            }
                            return actions;
                        }
                        CallPhase::Offering | CallPhase::Connecting | CallPhase::Connected => {
                            self.ensure_peer(&sender_pk, "connecting");
                            self.move_pre_session_ice_to_peer_pending(&call_id, &sender_pk);
                            actions.push(EngineAction::AcceptMeshOfferAndAnswer {
                                call_id: call_id.clone(),
                                peer_pubkey: sender_pk.clone(),
                                remote_sdp: sdp,
                            });
                            // Mid-call invitee expansion: if we are already Connected and
                            // this offer reveals newly invited peers not yet in our mesh,
                            // existing Connected callees initiate offers toward them.
                            if self.state.phase == CallPhase::Connected {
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

                // New incoming call while Idle (or Ended cooldown): enforce caller allowlist.
                if !Self::allowlist_permits(ctx) {
                    return actions;
                }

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
                {
                    return actions;
                }
                if self.state.phase == CallPhase::Offering {
                    self.state.phase = CallPhase::Connecting;
                    actions.push(EngineAction::SpawnConnectingTimer {
                        session_gen: self.session_gen,
                        call_id: call_id.clone(),
                    });
                }
                self.ensure_peer(&sender_pk, "connecting");
                if let Some(peer) = self.state.peers.iter_mut().find(|p| p.pubkey == sender_pk) {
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
                let is_active_matching = self.state.call_id.as_deref() == Some(call_id.as_str())
                    && matches!(
                        self.state.phase,
                        CallPhase::Offering | CallPhase::Connecting | CallPhase::Connected
                    );
                if !is_active_matching {
                    // Layer 1: pre-session / ringing buffer (bounded, preserved across accept).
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
            }

            CallSignal::Hangup { call_id, reason } => {
                if self.state.call_id.as_deref() != Some(call_id.as_str())
                    || matches!(self.state.phase, CallPhase::Idle | CallPhase::Ended)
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
                    || matches!(self.state.phase, CallPhase::Idle | CallPhase::Ended)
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
                {
                    return actions;
                }
                if sdp_type == "offer" {
                    if self.making_offer.contains(&sender_pk) {
                        // Mid-call 25055 glare: HIGHER pubkey wins; lower rolls back!
                        if nip_ac::wins_renegotiation_glare(&local_pk, &sender_pk) {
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
                    });
                } else if sdp_type == "answer" {
                    self.making_offer.remove(&sender_pk);
                    actions.push(EngineAction::ApplyRenegotiate {
                        call_id,
                        peer_pubkey: sender_pk,
                        remote_sdp: sdp,
                        sdp_type,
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

async fn sign_and_publish_call_signal(
    to_peers: &[String],
    all_recipients: &[String],
    signal: &CallSignal,
) -> Result<(), String> {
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
    let mut target_pks: Vec<PublicKey> = Vec::new();
    for raw in to_peers {
        if let Ok(pk) = PublicKey::parse(raw.trim())
            && !target_pks.contains(&pk)
        {
            target_pks.push(pk);
            if !recipient_pks.contains(&pk) {
                recipient_pks.push(pk);
            }
        }
    }
    if target_pks.is_empty() {
        return Err("No valid target peer pubkeys for call signal".to_string());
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

    let mut delivered_any = false;
    let mut last_err: Option<String> = None;

    for target_pk in target_pks {
        let wrap = nip_ac::wrap_signed_inner_call_event(&signed_inner, target_pk, now_secs)?;
        let relays = resolve_target_relays_for_peer(target_pk, Some(local_pk)).await;
        if relays.is_empty() {
            last_err = Some(format!(
                "No target relays available for peer {}",
                target_pk.to_hex()
            ));
            continue;
        }
        match crate::stores::nostr_client::send_presigned_event_confirmed_classified(
            wrap,
            relays,
            Duration::from_secs(4),
            Duration::from_secs(3),
            false,
        )
        .await
        {
            Ok(outcome) if outcome.any_accepted() || outcome.any_possibly_exposed() => {
                delivered_any = true;
            }
            Ok(outcome) => {
                last_err = Some(outcome.summary_error());
            }
            Err(err) => {
                last_err = Some(err);
            }
        }
    }

    if delivered_any {
        Ok(())
    } else {
        Err(last_err.unwrap_or_else(|| "Failed to deliver call signaling event".to_string()))
    }
}

fn spawn_bridge_event_pump(expected_gen: u64) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    nostrblue_platform::spawn::spawn_forever_catch_unwind("webrtc_bridge_pump", async move {
        loop {
            let active = {
                let engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
                engine.session_gen == expected_gen
                    && !matches!(engine.state.phase, CallPhase::Idle | CallPhase::Ended)
            };
            if !active {
                break;
            }
            let events = webrtc::drain_bridge_events().await;
            for ev in events {
                handle_webrtc_bridge_event(ev).await;
            }
            nostrblue_platform::timer::sleep_ms(50).await;
        }
    });
}

fn spawn_native_call_action_pump(expected_gen: u64) {
    if !cfg!(feature = "mobile_platform") || dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    nostrblue_platform::spawn::spawn_forever_catch_unwind("native_call_actions_pump", async move {
        loop {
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

fn spawn_ring_timers(session_gen: u64, call_id: String) {
    spawn_native_call_action_pump(session_gen);
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let cid_primary = call_id.clone();
    nostrblue_platform::spawn::spawn_forever_catch_unwind("call_ring_timeout", async move {
        nostrblue_platform::timer::sleep(Duration::from_secs(RING_TIMEOUT_SECS)).await;
        let (snapshot, actions) = {
            let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
            let actions = engine.on_ring_timeout(session_gen, &cid_primary);
            (engine.state.clone(), actions)
        };
        if !actions.is_empty() {
            sync_call_signals(&snapshot);
            execute_engine_actions(actions).await;
        }
    });

    nostrblue_platform::spawn::spawn_forever_catch_unwind("call_ring_watchdog", async move {
        nostrblue_platform::timer::sleep(Duration::from_secs(RING_WATCHDOG_SECS)).await;
        let (snapshot, actions) = {
            let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
            let actions = engine.on_ring_timeout(session_gen, &call_id);
            (engine.state.clone(), actions)
        };
        if !actions.is_empty() {
            sync_call_signals(&snapshot);
            execute_engine_actions(actions).await;
        }
    });
}

fn spawn_connecting_timer(session_gen: u64, call_id: String) {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    nostrblue_platform::spawn::spawn_forever_catch_unwind("call_connecting_timeout", async move {
        nostrblue_platform::timer::sleep(Duration::from_secs(CONNECTING_TIMEOUT_SECS)).await;
        let (snapshot, actions) = {
            let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
            let actions = engine.on_connecting_timeout(session_gen, &call_id);
            (engine.state.clone(), actions)
        };
        if !actions.is_empty() {
            sync_call_signals(&snapshot);
            execute_engine_actions(actions).await;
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

async fn execute_engine_actions(actions: Vec<EngineAction>) {
    let (ice_servers, force_relay_only, _) = current_call_network_config();
    for action in actions {
        match action {
            EngineAction::SendSignal {
                to_peers,
                all_recipients,
                signal,
            } => {
                if let Err(err) =
                    sign_and_publish_call_signal(&to_peers, &all_recipients, &signal).await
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
                match webrtc::accept_offer_create_answer(
                    &peer_pubkey,
                    &remote_sdp,
                    &ice_servers,
                    force_relay_only,
                )
                .await
                {
                    Ok(answer_sdp) => {
                        let queued_ice = {
                            let mut engine =
                                CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
                            engine.mark_remote_desc_set_and_drain_ice(&call_id, &peer_pubkey)
                        };
                        flush_ice_candidates(&peer_pubkey, queued_ice).await;
                        let signal = CallSignal::Answer {
                            call_id,
                            sdp: answer_sdp,
                        };
                        if let Err(err) = sign_and_publish_call_signal(
                            std::slice::from_ref(&peer_pubkey),
                            std::slice::from_ref(&peer_pubkey),
                            &signal,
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
                match webrtc::create_offer(&peer_pubkey, &ice_servers, force_relay_only).await {
                    Ok(sdp) => {
                        let signal = CallSignal::Offer {
                            call_id,
                            call_type,
                            sdp,
                            recipients: all_recipients.clone(),
                            group_id,
                        };
                        if let Err(err) = sign_and_publish_call_signal(
                            std::slice::from_ref(&peer_pubkey),
                            &all_recipients,
                            &signal,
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
                match webrtc::apply_remote_answer(&peer_pubkey, &remote_sdp).await {
                    Ok(()) => {
                        let queued_ice = {
                            let mut engine =
                                CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
                            engine.mark_remote_desc_set_and_drain_ice(&call_id, &peer_pubkey)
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
                if let Err(err) = webrtc::rollback_local_description(&peer_pubkey).await {
                    log::warn!("Failed rolling back local description for {peer_pubkey}: {err}");
                }
            }
            EngineAction::ApplyRenegotiate {
                call_id,
                peer_pubkey,
                remote_sdp,
                sdp_type,
            } => {
                match webrtc::apply_renegotiate(
                    &peer_pubkey,
                    &remote_sdp,
                    &sdp_type,
                    &ice_servers,
                    force_relay_only,
                )
                .await
                {
                    Ok(Some(answer_sdp)) => {
                        let signal = CallSignal::Renegotiate {
                            call_id,
                            sdp: answer_sdp,
                            sdp_type: "answer".to_string(),
                        };
                        if let Err(err) = sign_and_publish_call_signal(
                            std::slice::from_ref(&peer_pubkey),
                            std::slice::from_ref(&peer_pubkey),
                            &signal,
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
                let caller_name = resolve_display_name(&caller_pubkey);
                webrtc::notify_native_call_ringing(&call_id, &caller_name, is_video);
            }
            EngineAction::NotifyNativeConnected {
                call_id,
                peer_pubkey,
                is_video,
            } => {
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
                spawn_ring_timers(session_gen, call_id);
            }
            EngineAction::SpawnConnectingTimer {
                session_gen,
                call_id,
            } => {
                spawn_connecting_timer(session_gen, call_id);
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

async fn abort_active_call_with_reason(reason: &str) {
    let (ended_snapshot, actions) = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        let mut actions = Vec::new();
        engine.transition_to_ended(Some(reason.to_string()), &mut actions);
        (engine.state.clone(), actions)
    };
    sync_call_signals(&ended_snapshot);
    execute_engine_actions(actions).await;
}

/// Start an outgoing 1:1 or group WebRTC call to `peer_pubkeys` and return its `call_id`.
pub async fn start_call(
    peer_pubkeys: Vec<String>,
    call_type: CallType,
) -> Result<String, String> {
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
    let (audio_dev, video_dev) = {
        let engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        if !matches!(engine.state.phase, CallPhase::Idle | CallPhase::Ended) {
            return Err("A call is already in progress".to_string());
        }
        (
            engine.state.selected_audio_device.clone(),
            engine.state.selected_video_device.clone(),
        )
    };

    webrtc::ensure_webrtc_script_loaded().await?;
    webrtc::start_local_media(
        call_type == CallType::Video,
        audio_dev.as_deref(),
        video_dev.as_deref(),
    )
    .await?;

    let call_id = uuid::Uuid::new_v4().to_string();
    let now_secs = nostrblue_platform::timestamp::now_secs();
    let (session_gen, snapshot) = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        let next_gen = engine.begin_outgoing(OutgoingCallParams {
            call_id: call_id.clone(),
            local_pk,
            peer_pubkeys: normalized_peers.clone(),
            call_type,
            now_secs,
            force_relay_only,
            proxy_warning_active,
        })?;
        (next_gen, engine.state.clone())
    };
    sync_call_signals(&snapshot);
    spawn_bridge_event_pump(session_gen);
    spawn_ring_timers(session_gen, call_id.clone());

    let group_id = (normalized_peers.len() > 1).then(|| call_id.clone());
    let mut sent_any = false;
    let mut last_err: Option<String> = None;

    for peer_pk in &normalized_peers {
        match webrtc::create_offer(peer_pk, &ice_servers, force_relay_only).await {
            Ok(sdp) => {
                let signal = CallSignal::Offer {
                    call_id: call_id.clone(),
                    call_type,
                    sdp,
                    recipients: normalized_peers.clone(),
                    group_id: group_id.clone(),
                };
                match sign_and_publish_call_signal(
                    std::slice::from_ref(peer_pk),
                    &normalized_peers,
                    &signal,
                )
                .await
                {
                    Ok(()) => sent_any = true,
                    Err(err) => {
                        log::warn!("Failed publishing call offer to {peer_pk}: {err}");
                        last_err = Some(err);
                    }
                }
            }
            Err(err) => {
                log::warn!("Failed creating WebRTC offer for {peer_pk}: {err}");
                last_err = Some(err);
            }
        }
    }

    if !sent_any {
        abort_active_call_with_reason("offer_failed").await;
        return Err(last_err.unwrap_or_else(|| "Failed to send call offer".to_string()));
    }

    Ok(call_id)
}

/// Accept the currently ringing incoming call, preserving pre-session ICE candidates
/// and initiating lower-pubkey callee-to-callee mesh connections when in a group call.
pub async fn accept_incoming_call() -> Result<(), String> {
    let local_pk = current_local_pubkey_hex()?;
    let (plan, snapshot) = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        let plan = engine.prepare_accept_incoming(&local_pk)?;
        (plan, engine.state.clone())
    };
    sync_call_signals(&snapshot);

    if let Err(err) = webrtc::ensure_webrtc_script_loaded().await {
        abort_active_call_with_reason("media_error").await;
        return Err(err);
    }

    if let Err(err) = webrtc::start_local_media(
        plan.call_type == CallType::Video,
        plan.selected_audio_device.as_deref(),
        plan.selected_video_device.as_deref(),
    )
    .await
    {
        abort_active_call_with_reason("media_error").await;
        return Err(err);
    }

    spawn_bridge_event_pump(plan.session_gen);
    spawn_connecting_timer(plan.session_gen, plan.call_id.clone());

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
            abort_active_call_with_reason("answer_failed").await;
            return Err(err);
        }
    };

    let caller_ice = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        engine.mark_remote_desc_set_and_drain_ice(&plan.call_id, &plan.caller_pubkey)
    };
    flush_ice_candidates(&plan.caller_pubkey, caller_ice).await;

    // Publish Answer to caller AND self-copy to local_pk so other signed-in devices stop ringing.
    let answer_signal = CallSignal::Answer {
        call_id: plan.call_id.clone(),
        sdp: answer_sdp,
    };
    if let Err(err) = sign_and_publish_call_signal(
        &[plan.caller_pubkey.clone(), local_pk],
        std::slice::from_ref(&plan.caller_pubkey),
        &answer_signal,
    )
    .await
    {
        abort_active_call_with_reason("answer_send_failed").await;
        return Err(err);
    }

    // Answer any additional peer mesh offers queued while ringing.
    for (mesh_peer, remote_sdp) in plan.pending_mesh_offers {
        match webrtc::accept_offer_create_answer(
            &mesh_peer,
            &remote_sdp,
            &ice_servers,
            plan.force_relay_only,
        )
        .await
        {
            Ok(mesh_answer_sdp) => {
                let queued_ice = {
                    let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
                    engine.mark_remote_desc_set_and_drain_ice(&plan.call_id, &mesh_peer)
                };
                flush_ice_candidates(&mesh_peer, queued_ice).await;
                let mesh_answer = CallSignal::Answer {
                    call_id: plan.call_id.clone(),
                    sdp: mesh_answer_sdp,
                };
                let _ = sign_and_publish_call_signal(
                    std::slice::from_ref(&mesh_peer),
                    std::slice::from_ref(&mesh_peer),
                    &mesh_answer,
                )
                .await;
            }
            Err(err) => {
                log::warn!("Failed answering queued mesh offer from {mesh_peer}: {err}");
            }
        }
    }

    // Initial callee-to-callee mesh: initiate offers toward peers where `local_pk < peer_pk`.
    for mesh_peer in plan.initial_mesh_targets {
        match webrtc::create_offer(&mesh_peer, &ice_servers, plan.force_relay_only).await {
            Ok(mesh_sdp) => {
                let mesh_offer = CallSignal::Offer {
                    call_id: plan.call_id.clone(),
                    call_type: plan.call_type,
                    sdp: mesh_sdp,
                    recipients: plan.all_recipients.clone(),
                    group_id: plan.group_id.clone(),
                };
                if let Err(err) = sign_and_publish_call_signal(
                    std::slice::from_ref(&mesh_peer),
                    &plan.all_recipients,
                    &mesh_offer,
                )
                .await
                {
                    log::warn!("Failed sending initial mesh offer to {mesh_peer}: {err}");
                }
            }
            Err(err) => {
                log::warn!("Failed creating initial mesh offer for {mesh_peer}: {err}");
            }
        }
    }

    Ok(())
}

/// Reject the currently ringing incoming call, notifying both the caller and other own devices.
pub async fn reject_incoming_call(reason: Option<&str>) -> Result<(), String> {
    let local_pk = current_local_pubkey_hex()?;
    let (call_id, caller_pubkey, snapshot) = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        if engine.state.phase != CallPhase::IncomingCall {
            return Err("No incoming call to reject".to_string());
        }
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
        engine.mark_call_completed(&call_id);
        engine.session_gen = engine.session_gen.wrapping_add(1);
        engine.clear_to_idle();
        (call_id, caller_pubkey, engine.state.clone())
    };
    sync_call_signals(&snapshot);
    webrtc::notify_native_call_ended();

    let signal = CallSignal::Reject {
        call_id,
        reason: reason.map(str::to_string),
    };
    sign_and_publish_call_signal(
        &[caller_pubkey.clone(), local_pk],
        std::slice::from_ref(&caller_pubkey),
        &signal,
    )
    .await
}

/// Hang up the active call (or reject if still ringing), tear down WebRTC, and notify peers.
pub async fn hangup_call(reason: Option<&str>) {
    let (prev_phase, call_id, peer_pubkeys, caller_pubkey, snapshot, session_gen) = {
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
        )
    };
    sync_call_signals(&snapshot);
    webrtc::teardown_all_calls().await;
    webrtc::notify_native_call_ended();
    spawn_ended_cleanup_timer(session_gen);

    if let Some(call_id) = call_id {
        if prev_phase == CallPhase::IncomingCall {
            if let Some(caller_pk) = caller_pubkey {
                let mut targets = vec![caller_pk.clone()];
                if let Ok(local_pk) = current_local_pubkey_hex() {
                    targets.push(local_pk);
                }
                let signal = CallSignal::Reject {
                    call_id,
                    reason: reason.map(str::to_string),
                };
                let _ = sign_and_publish_call_signal(&targets, &[caller_pk], &signal).await;
            }
        } else if !peer_pubkeys.is_empty() {
            let signal = CallSignal::Hangup {
                call_id,
                reason: reason.map(str::to_string),
            };
            let _ = sign_and_publish_call_signal(&peer_pubkeys, &peer_pubkeys, &signal).await;
        }
    }
}

/// Toggle local microphone mute state and return the new `is_muted` value.
pub async fn toggle_mute() -> Result<bool, String> {
    let next_muted = {
        let engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        !engine.state.is_muted
    };
    webrtc::set_audio_muted(next_muted).await?;
    let snapshot = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        engine.state.is_muted = next_muted;
        engine.state.clone()
    };
    sync_call_signals(&snapshot);
    Ok(next_muted)
}

/// Toggle local camera video track and return the new `is_video_enabled` value.
pub async fn toggle_video() -> Result<bool, String> {
    let next_enabled = {
        let engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        !engine.state.is_video_enabled
    };
    webrtc::set_video_enabled(next_enabled).await?;
    let snapshot = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        engine.state.is_video_enabled = next_enabled;
        engine.state.clone()
    };
    sync_call_signals(&snapshot);
    Ok(next_enabled)
}

/// Toggle screen sharing and return whether screen sharing is now active.
pub async fn toggle_screen_share() -> Result<bool, String> {
    let desired = {
        let engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        !engine.state.is_screen_sharing
    };
    let active = webrtc::set_screen_share(desired).await?;
    let snapshot = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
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

    let now_secs = nostrblue_platform::timestamp::now_secs();
    let init_ts = *CALL_WATCHER_INIT_SECS.peek();

    // Enforce kind, ciphertext ceiling, outer freshness, init cutoff, and outer Schnorr sig
    // strictly BEFORE calling the signer's NIP-44 decrypt.
    if let Err(err) = nip_ac::validate_outer_call_wrap(&wrap_event, now_secs, init_ts) {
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

    let envelope = match nip_ac::verify_and_parse_inner_call_json(&inner_json, now_secs, init_ts) {
        Ok(env) => env,
        Err(err) => {
            log::debug!(
                "Rejected inner call signaling event in wrap {}: {err}",
                wrap_event.id
            );
            return;
        }
    };

    let Ok(local_pk) = current_local_pubkey_hex() else {
        return;
    };

    if envelope.sender_pubkey != local_pk && is_sender_blocked(&envelope.sender_pubkey) {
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
        local_pk,
        now_secs,
        allowlist,
        is_known_contact: effective_is_known_contact,
        is_following: effective_is_following,
        force_relay_only,
        proxy_warning_active,
    };

    let (snapshot, actions) = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        let actions = engine.on_incoming_envelope(envelope, &ctx);
        (engine.state.clone(), actions)
    };
    sync_call_signals(&snapshot);
    execute_engine_actions(actions).await;
}

/// Process a single event emitted by the platform WebRTC bridge.
pub async fn handle_webrtc_bridge_event(event: WebRtcBridgeEvent) {
    let now_secs = nostrblue_platform::timestamp::now_secs();
    let (snapshot, actions) = {
        let mut engine = CALL_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        let actions = engine.on_bridge_event(event, now_secs);
        (engine.state.clone(), actions)
    };
    sync_call_signals(&snapshot);
    execute_engine_actions(actions).await;
}

/// Pure in-memory signal and engine reset (used by `account_reset::reset_account_signals`
/// and its host registry test without spawning platform WebRTC tasks).
pub fn reset_call_signals_in_memory() {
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

    fn envelope(sender: &str, event_id: &str, signal: CallSignal) -> VerifiedCallEnvelope {
        VerifiedCallEnvelope {
            sender_pubkey: sender.to_string(),
            recipient_pubkeys: Vec::new(),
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
                peer_pubkeys: vec![caller],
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
                "ev-a2",
                CallSignal::Offer {
                    call_id: "c-allow-2".to_string(),
                    call_type: CallType::Voice,
                    sdp: "v=0\r\n".to_string(),
                    recipients: vec![local],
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
}
