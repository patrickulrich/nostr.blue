//! Per-room state for the active Nest (NIP-53 live audio room).
//!
//! Modeled on `MusicPlayerState` — a singleton `GlobalStore<T>` so audio
//! survives navigation across the app (mirrors how the music player keeps
//! playing when the user browses away from a track). Only one nest can be
//! active at a time (microphone capture is exclusive per app; PiP is one
//! room at a time; the Android foreground service is one notification).
//!
//! Action functions are colocated with state (matches `music_player.rs`).
//! Field-level surgical writes go through `NEST_ROOM.resolve().field().write()`
//! so background tasks (presence heartbeat, cliff detector, level poll) can
//! update one field without invalidating subscribers of sibling fields.

use crate::services::nests_audio::{AudioDeviceInfo, ConnectionState};
use crate::utils::nips::nip53::{MeetingSpace, RoomPresence};
use dioxus::prelude::*;
use dioxus_stores::Store;
use std::collections::{HashMap, HashSet};

/// Singleton state for the currently active nest room.
///
/// `naddr` / `coordinate` / `publisher_id` identify which room the state
/// belongs to. When the user navigates to a different room, `init_for_room`
/// replaces the whole state.
#[derive(Clone, Debug, PartialEq, Store)]
pub struct NestRoomState {
    // Identity (populated by `init_for_room`)
    pub naddr: String,
    pub coordinate: String,
    pub publisher_id: String,
    /// Effective relay set for the active room (NIP-65 ∪ naddr hints ∪
    /// room `relays` tag). Populated after `parse_meeting_space` succeeds.
    /// Used by all room subscriptions (presence, room updates, admin
    /// commands, chat) so edits and stage promotions on a room-specific
    /// relay are received. Empty until the room event loads.
    pub room_relays: Vec<String>,
    /// Relay URLs added to the SDK pool by `relay::ensure_room_relays` for
    /// this room view (GOSSIP-only, durable while the viewer is mounted).
    /// Removed again on unmount so foreign rooms don't accumulate pool
    /// members.
    pub pool_added_relays: Vec<String>,

    // Room data
    pub space: Option<MeetingSpace>,
    pub loading: bool,
    pub error: Option<String>,

    // Audio session
    pub is_joined: bool,
    pub is_muted: bool,
    pub is_publishing: bool,
    pub hand_raised: bool,
    pub onstage: bool,
    pub audio_error: Option<String>,
    pub connection_state: ConnectionState,
    /// Persists across reconnects once the user has been demoted from speaker.
    /// Cleared only when the host re-promotes the user (Phase 1.4 detects the
    /// role transition).
    pub declined_publish: bool,

    // Participants
    pub participants: Vec<RoomPresence>,
    pub subscribed_pubkeys: HashSet<String>,
    /// Speaker pubkeys discovered directly via MoQ ANNOUNCE so reconcile can
    /// subscribe even before their kind-10312 presence arrives on Nostr.
    pub announced_speakers: HashSet<String>,
    /// Remote pubkeys whose decoded audio level is currently above threshold.
    pub speaking_now: HashSet<String>,
    /// Per-speaker local gain overrides ("local hush"), 0.0..=2.0 (default 1.0).
    pub participant_volumes: HashMap<String, f32>,
    /// Master output volume for remote speakers (0.0..=1.5, default 1.0).
    pub master_volume: f32,
    /// Local deafen toggle (silences all remote speaker audio locally).
    pub is_deafened: bool,
    /// Selected microphone input device ID (`None` = system default).
    pub selected_input_device: Option<String>,
    /// Available audio input devices populated when audio settings open or on join.
    pub available_input_devices: Vec<AudioDeviceInfo>,
    /// Hands the host has explicitly denied, hidden from the local
    /// SpeakerQueue. Local-only by design: the reference wire protocol has no
    /// "deny" event (EGG-07 has promote/demote/kick only), and re-publishing
    /// the 30312 for a never-promoted listener would append a meaningless
    /// `["p", _, _, "participant"]` tag. Cleared when the user lowers their
    /// hand or leaves, so a future re-raise surfaces again.
    pub denied_hands: HashSet<String>,

    // Speaking detection (local mic)
    pub mic_level: f32,
    pub local_speaking: bool,

    // Cliff detector state. Instant isn't serde-friendly and the store is
    // never persisted, so we store unix seconds.
    pub last_frame_at: HashMap<String, f64>,
    pub cliff_backoff_step: u32,

    // UI ephemera
    pub show_host_leave_confirm: bool,
    /// True when the host promoted this user and the consent dialog should be shown.
    pub speaker_invite_pending: bool,
    /// True when the user minimized the room to browse elsewhere while staying joined.
    pub is_minimized: bool,
    /// Active tab in the room view. Stored on the singleton so the
    /// selection survives PiP transitions and component re-mounts.
    pub active_room_tab: RoomTab,
}

/// Tabs in the room view. Hands is host-only and only shown when
/// there's at least one raised hand.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RoomTab {
    #[default]
    Chat,
    Audience,
    Hands,
}

impl Default for NestRoomState {
    fn default() -> Self {
        Self {
            naddr: String::new(),
            coordinate: String::new(),
            publisher_id: String::new(),
            room_relays: Vec::new(),
            pool_added_relays: Vec::new(),
            space: None,
            loading: true,
            error: None,
            is_joined: false,
            // Match prior behavior: enter the room muted by default so the
            // user must explicitly unmute. Avoids hot-mic on join.
            is_muted: true,
            is_publishing: false,
            hand_raised: false,
            onstage: false,
            audio_error: None,
            connection_state: ConnectionState::Disconnected,
            declined_publish: false,
            participants: Vec::new(),
            subscribed_pubkeys: HashSet::new(),
            announced_speakers: HashSet::new(),
            speaking_now: HashSet::new(),
            participant_volumes: HashMap::new(),
            master_volume: 1.0,
            is_deafened: false,
            selected_input_device: None,
            available_input_devices: Vec::new(),
            denied_hands: HashSet::new(),
            mic_level: 0.0,
            local_speaking: false,
            last_frame_at: HashMap::new(),
            cliff_backoff_step: 0,
            show_host_leave_confirm: false,
            speaker_invite_pending: false,
            is_minimized: false,
            active_room_tab: RoomTab::Chat,
        }
    }
}

/// The singleton nest room state. Reads/writes follow the same pattern as
/// `MUSIC_PLAYER` (`src/stores/audio/music_player.rs:496`).
pub static NEST_ROOM: GlobalStore<NestRoomState> = Global::new(NestRoomState::default);

// Sibling task-handle signals. Pattern from `stores/ui/notifications.rs:16`:
// the store holds the state; task handles live in sibling globals so they can
// be cancelled on reset without coupling state writes to task lifecycle.
static HEARTBEAT_TASK: GlobalSignal<Option<dioxus::core::Task>> = Signal::global(|| None);
static CLIFF_TASK: GlobalSignal<Option<dioxus::core::Task>> = Signal::global(|| None);
static JWT_REFRESH_TASK: GlobalSignal<Option<dioxus::core::Task>> = Signal::global(|| None);
static LEVEL_POLL_TASK: GlobalSignal<Option<dioxus::core::Task>> = Signal::global(|| None);

/// Maximum age (seconds) for a kind-10312 Nest room presence event to be
/// considered live (6-minute EGG-04 staleness threshold).
pub const PRESENCE_FRESHNESS_SECS: u64 = 360;
/// Maximum allowed future clock skew (seconds) on incoming kind-10312 presence
/// timestamps.
pub const PRESENCE_MAX_FUTURE_SKEW_SECS: u64 = 120;

/// Returns `true` when a kind-10312 `created_at` falls inside the active
/// presence freshness window `[now_secs - PRESENCE_FRESHNESS_SECS, now_secs + PRESENCE_MAX_FUTURE_SKEW_SECS]`.
pub fn is_fresh_presence(created_at: u64, now_secs: u64) -> bool {
    let min_ts = now_secs.saturating_sub(PRESENCE_FRESHNESS_SECS);
    let max_ts = now_secs.saturating_add(PRESENCE_MAX_FUTURE_SKEW_SECS);
    created_at >= min_ts && created_at <= max_ts
}

/// Pure participant upsert with timestamp freshness and recency enforcement.
/// Returns `true` if `list` was inserted or updated.
fn upsert_participant_in(
    list: &mut Vec<RoomPresence>,
    p: RoomPresence,
    now_secs: u64,
) -> bool {
    if !is_fresh_presence(p.created_at, now_secs) {
        return false;
    }
    if let Some(idx) = list.iter().position(|x| x.pubkey == p.pubkey) {
        if p.created_at < list[idx].created_at
            || (p.created_at == list[idx].created_at && p.event_id == list[idx].event_id)
        {
            false
        } else {
            list[idx] = p;
            true
        }
    } else {
        list.push(p);
        true
    }
}

/// Replace the whole state with defaults, stop platform audio/PiP indicators,
/// cancel all background tasks, and asynchronously tear down any active MoQ
/// session and room-scoped relay pool memberships.
/// Called on logout (`account_reset`), when the viewer/host unmounts, or when
/// switching rooms.
pub fn reset() {
    if dioxus::core::Runtime::try_current().is_none() {
        return;
    }
    let (active_pid, was_joined, was_connecting, active_coord, added_relays) = {
        let s = NEST_ROOM.peek();
        (
            s.publisher_id.clone(),
            s.is_joined,
            matches!(
                s.connection_state,
                ConnectionState::Connecting
                    | ConnectionState::Authenticating
                    | ConnectionState::Connected
                    | ConnectionState::Publishing
            ),
            s.coordinate.clone(),
            s.pool_added_relays.clone(),
        )
    };
    if was_joined && !active_coord.is_empty() {
        crate::services::nests_audio::room::publish_presence_goodbye(&active_coord);
    }
    for task_sig in [&HEARTBEAT_TASK, &CLIFF_TASK, &JWT_REFRESH_TASK, &LEVEL_POLL_TASK] {
        if let Some(t) = task_sig.write().take() {
            t.cancel();
        }
    }
    *NEST_ROOM.write() = NestRoomState::default();
    if *nostrblue_core::lifecycle::NEST_ROOM_ACTIVE.peek() {
        *nostrblue_core::lifecycle::NEST_ROOM_ACTIVE.write() = false;
    }
    #[cfg(feature = "mobile_platform")]
    if was_joined || was_connecting {
        let _ = crate::platform::pip::set_nest_active(false);
        #[cfg(all(target_os = "android", feature = "mobile_platform"))]
        {
            let _ = crate::services::nests_audio::android::stop_nest_notification();
        }
    }
    let should_leave = (was_joined || was_connecting) && !active_pid.is_empty();
    if should_leave || !added_relays.is_empty() {
        crate::platform::spawn::spawn_forever_catch_unwind("nest_reset_teardown", async move {
            if should_leave {
                let _ = crate::services::nests_audio::room::leave_room(&active_pid).await;
            }
            if !added_relays.is_empty()
                && let Some(client) = crate::stores::nostr_client::get_client()
            {
                crate::stores::relay::room_relays::cleanup_room_relays(&client, &added_relays)
                    .await;
            }
        });
    }
}

/// Initialize state for a new room. Cleanly leaves any previous joined room
/// before replacing state. Called from `NestViewer` when entering a different room.
pub fn init_for_room(naddr: &str) {
    let (prev_joined, prev_pid, prev_coord, prev_added) = {
        let s = NEST_ROOM.peek();
        (
            s.is_joined,
            s.publisher_id.clone(),
            s.coordinate.clone(),
            s.pool_added_relays.clone(),
        )
    };
    if prev_joined && !prev_coord.is_empty() {
        crate::services::nests_audio::room::publish_presence_goodbye(&prev_coord);
    }
    // Cancel any tasks tied to the previous room.
    for task_sig in [&HEARTBEAT_TASK, &CLIFF_TASK, &JWT_REFRESH_TASK, &LEVEL_POLL_TASK] {
        if let Some(t) = task_sig.write().take() {
            t.cancel();
        }
    }
    let parsed = crate::utils::nips::nip19::parse_naddr(naddr).ok();
    let coordinate = parsed
        .as_ref()
        .map(|p| format!("{}:{}:{}", p.kind, p.pubkey, p.identifier))
        .unwrap_or_default();
    let my_pk = crate::stores::auth_store::get_pubkey().unwrap_or_default();
    let publisher_id = format!("nest-{}-{my_pk}", naddr);
    {
        let mut state = NEST_ROOM.write();
        *state = NestRoomState::default();
        state.naddr = naddr.to_string();
        state.coordinate = coordinate;
        state.publisher_id = publisher_id;
    }
    if prev_joined {
        if dioxus::core::Runtime::try_current().is_some()
            && *nostrblue_core::lifecycle::NEST_ROOM_ACTIVE.peek()
        {
            *nostrblue_core::lifecycle::NEST_ROOM_ACTIVE.write() = false;
        }
        #[cfg(feature = "mobile_platform")]
        {
            let _ = crate::platform::pip::set_nest_active(false);
            #[cfg(all(target_os = "android", feature = "mobile_platform"))]
            {
                let _ = crate::services::nests_audio::android::stop_nest_notification();
            }
        }
    }
    if prev_joined
        && !prev_pid.is_empty()
        && dioxus::core::Runtime::try_current().is_some()
    {
        crate::platform::spawn::spawn_forever_catch_unwind("nest_switch_leave", async move {
            let _ = crate::services::nests_audio::room::leave_room(&prev_pid).await;
        });
    }
    if !prev_added.is_empty()
        && let Some(client) = crate::stores::nostr_client::get_client()
    {
        crate::platform::spawn::spawn_detached(async move {
            crate::stores::relay::room_relays::cleanup_room_relays(&client, &prev_added).await;
        });
    }
}

/// Initialize the store for `naddr` only if the store isn't already holding
/// state for that exact room. Returns true if a (re)init happened.
///
/// This lets the user navigate away from the viewer and back without losing
/// audio session state (mirrors `MUSIC_PLAYER` surviving navigation).
pub fn ensure_initialized_for(naddr: &str) -> bool {
    let current = NEST_ROOM.peek().naddr.clone();
    if current == naddr {
        return false;
    }
    init_for_room(naddr);
    true
}

/// Reset all live audio session state after an explicit Leave, Kick, Room Close,
/// or fatal Disconnect while keeping room metadata intact for the viewer UI.
pub fn clear_session_audio_state() {
    for task_sig in [&HEARTBEAT_TASK, &CLIFF_TASK, &JWT_REFRESH_TASK, &LEVEL_POLL_TASK] {
        if let Some(t) = task_sig.write().take() {
            t.cancel();
        }
    }
    *NEST_ROOM.resolve().is_joined().write() = false;
    if *nostrblue_core::lifecycle::NEST_ROOM_ACTIVE.peek() {
        *nostrblue_core::lifecycle::NEST_ROOM_ACTIVE.write() = false;
    }
    *NEST_ROOM.resolve().is_muted().write() = true;
    *NEST_ROOM.resolve().is_publishing().write() = false;
    *NEST_ROOM.resolve().hand_raised().write() = false;
    *NEST_ROOM.resolve().onstage().write() = false;
    *NEST_ROOM.resolve().audio_error().write() = None;
    *NEST_ROOM.resolve().connection_state().write() = ConnectionState::Disconnected;
    *NEST_ROOM.resolve().declined_publish().write() = false;
    NEST_ROOM.resolve().subscribed_pubkeys().write().clear();
    NEST_ROOM.resolve().announced_speakers().write().clear();
    NEST_ROOM.resolve().speaking_now().write().clear();
    *NEST_ROOM.resolve().mic_level().write() = 0.0;
    *NEST_ROOM.resolve().local_speaking().write() = false;
    NEST_ROOM.resolve().last_frame_at().write().clear();
    *NEST_ROOM.resolve().cliff_backoff_step().write() = 0;
    *NEST_ROOM.resolve().show_host_leave_confirm().write() = false;
    *NEST_ROOM.resolve().speaker_invite_pending().write() = false;
    *NEST_ROOM.resolve().is_minimized().write() = false;
    #[cfg(feature = "mobile_platform")]
    {
        let _ = crate::platform::pip::set_nest_active(false);
        #[cfg(all(target_os = "android", feature = "mobile_platform"))]
        {
            let _ = crate::services::nests_audio::android::stop_nest_notification();
        }
    }
}

// ---------------------------------------------------------------------------
// Surgical per-field setters (match MUSIC_PLAYER.resolve().field().write()).
// ---------------------------------------------------------------------------

pub fn set_space(s: Option<MeetingSpace>) {
    let mut slot = NEST_ROOM.resolve().space();
    let mut guard = slot.write();
    if let (Some(existing), Some(incoming)) = (guard.as_ref(), s.as_ref())
        && existing.coordinate == incoming.coordinate
        && (incoming.created_at < existing.created_at
            || (incoming.created_at == existing.created_at
                && incoming.event_id >= existing.event_id))
    {
        return;
    }
    *guard = s;
}

/// Replace the effective relay set for the active room. Computed by
/// `relay::effective_room_relays` after the room event loads; re-computed
/// reactively in `NestViewer` whenever the user's NIP-65 pool changes.
pub fn set_room_relays(relays: Vec<String>) {
    *NEST_ROOM.resolve().room_relays().write() = relays;
}

/// Record relay URLs added to the SDK pool for this room view (merged, not
/// replaced — the room-update subscription can add more mid-session).
pub fn set_pool_added_relays(relays: Vec<String>) {
    NEST_ROOM.resolve().pool_added_relays().write().extend(relays);
}

/// Forget the tracked pool-added relays (after unmount cleanup has removed
/// them from the pool).
pub fn clear_pool_added_relays() {
    NEST_ROOM.resolve().pool_added_relays().write().clear();
}

pub fn set_loading(v: bool) {
    *NEST_ROOM.resolve().loading().write() = v;
}

pub fn set_error(e: Option<String>) {
    *NEST_ROOM.resolve().error().write() = e;
}

pub fn set_joined(v: bool) {
    *NEST_ROOM.resolve().is_joined().write() = v;
    if *nostrblue_core::lifecycle::NEST_ROOM_ACTIVE.peek() != v {
        *nostrblue_core::lifecycle::NEST_ROOM_ACTIVE.write() = v;
    }
}

pub fn set_muted(v: bool) {
    *NEST_ROOM.resolve().is_muted().write() = v;
}

pub fn set_publishing(v: bool) {
    *NEST_ROOM.resolve().is_publishing().write() = v;
}

pub fn set_hand_raised(v: bool) {
    *NEST_ROOM.resolve().hand_raised().write() = v;
}

pub fn set_onstage(v: bool) {
    *NEST_ROOM.resolve().onstage().write() = v;
}

pub fn set_audio_error(e: Option<String>) {
    *NEST_ROOM.resolve().audio_error().write() = e;
}

pub fn set_connection_state(state: ConnectionState) {
    let changed = *NEST_ROOM.resolve().connection_state().peek() != state;
    if changed {
        *NEST_ROOM.resolve().connection_state().write() = state;
    }
}

pub fn set_participant_volume(pubkey: String, volume: f32) {
    NEST_ROOM
        .resolve()
        .participant_volumes()
        .write()
        .insert(pubkey, volume.clamp(0.0, 2.0));
}

pub fn set_master_volume(volume: f32) {
    *NEST_ROOM.resolve().master_volume().write() = volume.clamp(0.0, 1.5);
}

pub fn set_deafened(v: bool) {
    *NEST_ROOM.resolve().is_deafened().write() = v;
}

pub fn set_selected_input_device(device_id: Option<String>) {
    *NEST_ROOM.resolve().selected_input_device().write() = device_id;
}

pub fn set_available_input_devices(devices: Vec<AudioDeviceInfo>) {
    *NEST_ROOM.resolve().available_input_devices().write() = devices;
}

pub fn set_minimized(v: bool) {
    if *NEST_ROOM.resolve().is_minimized().peek() != v {
        *NEST_ROOM.resolve().is_minimized().write() = v;
    }
}

pub fn set_speaker_invite_pending(v: bool) {
    if *NEST_ROOM.resolve().speaker_invite_pending().peek() != v {
        *NEST_ROOM.resolve().speaker_invite_pending().write() = v;
    }
}

pub fn set_announced_speakers(speakers: HashSet<String>) {
    let changed = *NEST_ROOM.resolve().announced_speakers().peek() != speakers;
    if changed {
        *NEST_ROOM.resolve().announced_speakers().write() = speakers;
    }
}

pub fn clear_subscribed_pubkeys() {
    NEST_ROOM.resolve().subscribed_pubkeys().write().clear();
}

pub fn clear_last_frame_at() {
    NEST_ROOM.resolve().last_frame_at().write().clear();
}

/// Remove participants whose latest kind-10312 presence is older than `ttl_secs`
/// (EGG-04: 6-minute staleness threshold), keeping departed peers from lingering
/// on stage or in the audience list when they disconnect without a goodbye event.
pub fn prune_stale_participants(now_secs: u64, ttl_secs: u64) {
    let cutoff = now_secs.saturating_sub(ttl_secs);
    // Pre-check via `.peek()` in a prior statement so clean sweeps do not
    // spuriously dirty subscribers, and execute each lens `.with_mut(...)`
    // sequentially because every `GlobalStore` field lens borrows the same
    // underlying `RefCell<NestRoomState>` (`P0-14`).
    let has_stale = {
        let participants = NEST_ROOM.resolve().participants();
        let peeked = participants.peek();
        peeked.iter().any(|p| p.created_at < cutoff)
    };
    if !has_stale {
        return;
    }
    let mut removed = Vec::new();
    NEST_ROOM.resolve().participants().with_mut(|list| {
        list.retain(|p| {
            let keep = p.created_at >= cutoff;
            if !keep {
                removed.push(p.pubkey.clone());
            }
            keep
        });
    });
    if removed.is_empty() {
        return;
    }
    let has_speaking = {
        let speaking = NEST_ROOM.resolve().speaking_now();
        let peeked = speaking.peek();
        removed.iter().any(|pk| peeked.contains(pk))
    };
    if has_speaking {
        NEST_ROOM.resolve().speaking_now().with_mut(|speaking| {
            for pk in &removed {
                speaking.remove(pk);
            }
        });
    }
    let has_frames = {
        let frames = NEST_ROOM.resolve().last_frame_at();
        let peeked = frames.peek();
        removed.iter().any(|pk| peeked.contains_key(pk))
    };
    if has_frames {
        NEST_ROOM.resolve().last_frame_at().with_mut(|frames| {
            for pk in &removed {
                frames.remove(pk);
            }
        });
    }
    let has_denied = {
        let denied = NEST_ROOM.resolve().denied_hands();
        let peeked = denied.peek();
        removed.iter().any(|pk| peeked.contains(pk))
    };
    if has_denied {
        NEST_ROOM.resolve().denied_hands().with_mut(|denied| {
            for pk in &removed {
                denied.remove(pk);
            }
        });
    }
}


pub fn set_declined_publish(v: bool) {
    *NEST_ROOM.resolve().declined_publish().write() = v;
}

pub fn set_show_host_leave_confirm(v: bool) {
    *NEST_ROOM.resolve().show_host_leave_confirm().write() = v;
}

pub fn set_active_room_tab(tab: RoomTab) {
    *NEST_ROOM.resolve().active_room_tab().write() = tab;
}

pub fn set_mic_level(v: f32) {
    let prev = *NEST_ROOM.resolve().mic_level().peek();
    if (prev - v).abs() > 0.005 || (v == 0.0 && prev != 0.0) {
        *NEST_ROOM.resolve().mic_level().write() = v;
    }
}

pub fn set_local_speaking(v: bool) {
    if *NEST_ROOM.resolve().local_speaking().peek() != v {
        *NEST_ROOM.resolve().local_speaking().write() = v;
    }
}

/// Upsert a participant by pubkey (replaces existing entry) after enforcing
/// kind-10312 timestamp freshness and recency so historical speakers from prior
/// sessions never resurface.
pub fn upsert_participant(p: RoomPresence) {
    let now_secs = crate::platform::timestamp::now_secs();
    if !is_fresh_presence(p.created_at, now_secs) {
        return;
    }
    // Capture what the denial-clearing logic needs before `p` is moved into
    // the participant list.
    let pubkey = p.pubkey.clone();
    let hand_raised = p.hand_raised;
    let updated = {
        let mut binding = NEST_ROOM.resolve().participants();
        let mut list = binding.write();
        upsert_participant_in(&mut list, p, now_secs)
    };
    // A denied user who lowers their hand (or leaves) clears the local
    // denial so a future re-raise surfaces in the SpeakerQueue again.
    if updated && !hand_raised {
        NEST_ROOM.resolve().denied_hands().write().remove(&pubkey);
    }
}

/// Locally hide a raised hand from the host's SpeakerQueue (deny). No wire
/// event — the reference protocol has none for this (see
/// `NestRoomState::denied_hands`).
pub fn deny_hand(pk: &str) {
    NEST_ROOM
        .resolve()
        .denied_hands()
        .write()
        .insert(pk.to_string());
}


pub fn mark_subscribed(pk: String) {
    NEST_ROOM.resolve().subscribed_pubkeys().write().insert(pk);
}

pub fn mark_unsubscribed(pk: &str) {
    NEST_ROOM
        .resolve()
        .subscribed_pubkeys()
        .write()
        .remove(pk);
}

pub fn record_frame(pubkey: String, unix_secs: f64) {
    NEST_ROOM
        .resolve()
        .last_frame_at()
        .write()
        .insert(pubkey, unix_secs);
}

pub fn set_cliff_backoff_step(v: u32) {
    *NEST_ROOM.resolve().cliff_backoff_step().write() = v;
}

pub fn mark_speaking(pubkey: String) {
    if !NEST_ROOM.resolve().speaking_now().peek().contains(&pubkey) {
        NEST_ROOM.resolve().speaking_now().write().insert(pubkey);
    }
}

pub fn mark_not_speaking(pubkey: &str) {
    if NEST_ROOM.resolve().speaking_now().peek().contains(pubkey) {
        NEST_ROOM
            .resolve()
            .speaking_now()
            .write()
            .remove(pubkey);
    }
}

// ---------------------------------------------------------------------------
// Background-task registration. Used by `nest_viewer.rs` and the audio layer.
// ---------------------------------------------------------------------------

pub fn set_heartbeat_task(t: dioxus::core::Task) {
    if let Some(old) = HEARTBEAT_TASK.write().replace(t) {
        old.cancel();
    }
}

pub fn set_cliff_task(t: dioxus::core::Task) {
    if let Some(old) = CLIFF_TASK.write().replace(t) {
        old.cancel();
    }
}

pub fn set_jwt_refresh_task(t: dioxus::core::Task) {
    if let Some(old) = JWT_REFRESH_TASK.write().replace(t) {
        old.cancel();
    }
}

pub fn set_level_poll_task(t: dioxus::core::Task) {
    if let Some(old) = LEVEL_POLL_TASK.write().replace(t) {
        old.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn presence(pubkey: &str, event_id: &str, created_at: u64, publishing: bool) -> RoomPresence {
        RoomPresence {
            event_id: event_id.to_string(),
            pubkey: pubkey.to_string(),
            room_coordinate: "30312:host:room-1".to_string(),
            created_at,
            hand_raised: false,
            muted: false,
            publishing,
            onstage: publishing,
        }
    }

    #[test]
    fn is_fresh_presence_enforces_stale_and_future_bounds() {
        let now = 1_700_000_500u64;
        assert!(is_fresh_presence(now, now));
        assert!(is_fresh_presence(now - PRESENCE_FRESHNESS_SECS, now));
        assert!(!is_fresh_presence(now - PRESENCE_FRESHNESS_SECS - 1, now));
        assert!(is_fresh_presence(now + PRESENCE_MAX_FUTURE_SKEW_SECS, now));
        assert!(!is_fresh_presence(
            now + PRESENCE_MAX_FUTURE_SKEW_SECS + 1,
            now
        ));
    }

    #[test]
    fn upsert_participant_in_rejects_stale_historical_and_older_events() {
        let now = 1_700_001_000u64;
        let mut list = Vec::new();

        // Stale presence from an earlier session is dropped.
        assert!(!upsert_participant_in(
            &mut list,
            presence("alice", "ev-old", now - PRESENCE_FRESHNESS_SECS - 5, true),
            now,
        ));
        assert!(list.is_empty());

        // Far-future skewed presence is dropped.
        assert!(!upsert_participant_in(
            &mut list,
            presence(
                "alice",
                "ev-future",
                now + PRESENCE_MAX_FUTURE_SKEW_SECS + 10,
                true
            ),
            now,
        ));
        assert!(list.is_empty());

        // Fresh presence is inserted.
        assert!(upsert_participant_in(
            &mut list,
            presence("alice", "ev-1", now - 20, true),
            now,
        ));
        assert_eq!(list.len(), 1);
        assert!(list[0].publishing);

        // Older event for the same pubkey is ignored.
        assert!(!upsert_participant_in(
            &mut list,
            presence("alice", "ev-0", now - 30, false),
            now,
        ));
        assert_eq!(list[0].event_id, "ev-1");
        assert!(list[0].publishing);

        // Exact duplicate event_id at same timestamp is a no-op.
        assert!(!upsert_participant_in(
            &mut list,
            presence("alice", "ev-1", now - 20, true),
            now,
        ));

        // Newer fresh event replaces the entry.
        assert!(upsert_participant_in(
            &mut list,
            presence("alice", "ev-2", now - 5, false),
            now,
        ));
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].event_id, "ev-2");
        assert!(!list[0].publishing);
    }

    #[test]
    fn prune_stale_participants_updates_fields_sequentially_without_borrow_panic() {
        let dom = VirtualDom::new(VNode::empty);
        dom.in_scope(ScopeId::ROOT, || {
            let now = 1_700_002_000u64;
            let stale_ts = now - PRESENCE_FRESHNESS_SECS - 10;
            let fresh_ts = now - 5;

            *NEST_ROOM.write() = NestRoomState::default();
            NEST_ROOM.resolve().participants().with_mut(|list| {
                list.push(presence("stale_pk", "ev-stale", stale_ts, true));
                list.push(presence("stale_quiet", "ev-quiet", stale_ts, false));
                list.push(presence("fresh_pk", "ev-fresh", fresh_ts, true));
            });
            NEST_ROOM.resolve().speaking_now().with_mut(|s| {
                s.insert("stale_pk".to_string());
                s.insert("fresh_pk".to_string());
            });
            NEST_ROOM.resolve().last_frame_at().with_mut(|f| {
                f.insert("stale_pk".to_string(), 100.0);
                f.insert("fresh_pk".to_string(), 200.0);
            });
            NEST_ROOM.resolve().denied_hands().with_mut(|d| {
                d.insert("stale_pk".to_string());
                d.insert("fresh_pk".to_string());
            });

            // Must prune all stale entries across all four store lenses without
            // triggering `AlreadyBorrowedMut`.
            prune_stale_participants(now, PRESENCE_FRESHNESS_SECS);

            assert_eq!(NEST_ROOM.resolve().participants().peek().len(), 1);
            assert_eq!(NEST_ROOM.resolve().participants().peek()[0].pubkey, "fresh_pk");
            assert!(!NEST_ROOM.resolve().speaking_now().peek().contains("stale_pk"));
            assert!(NEST_ROOM.resolve().speaking_now().peek().contains("fresh_pk"));
            assert!(!NEST_ROOM.resolve().last_frame_at().peek().contains_key("stale_pk"));
            assert!(NEST_ROOM.resolve().last_frame_at().peek().contains_key("fresh_pk"));
            assert!(!NEST_ROOM.resolve().denied_hands().peek().contains("stale_pk"));
            assert!(NEST_ROOM.resolve().denied_hands().peek().contains("fresh_pk"));

            // Re-running when nothing is stale is a clean no-op.
            prune_stale_participants(now, PRESENCE_FRESHNESS_SECS);
            assert_eq!(NEST_ROOM.resolve().participants().peek().len(), 1);

            reset();
        });
    }

    #[test]
    fn reset_outside_dioxus_runtime_is_safe_noop() {
        assert!(dioxus::core::Runtime::try_current().is_none());
        reset();
    }
}

