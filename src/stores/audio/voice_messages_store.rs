use dioxus::prelude::*;
use nostr::event::EventId;

/// Voice message playback state
#[derive(Clone, Debug, PartialEq)]
pub struct VoicePlaybackState {
    /// Currently playing voice message event ID
    pub currently_playing: Option<EventId>,
    /// Current playback time in seconds
    pub current_time: f64,
    /// Duration in seconds
    pub duration: f64,
    /// Volume (0.0 to 1.0)
    pub volume: f64,
    /// Is muted
    pub is_muted: bool,
    /// Active playback speed multiplier (`1.0`, `1.5`, `2.0`)
    pub playback_rate: f64,
}

impl Default for VoicePlaybackState {
    fn default() -> Self {
        Self {
            currently_playing: None,
            current_time: 0.0,
            duration: 0.0,
            volume: 0.8,
            is_muted: false,
            playback_rate: 1.0,
        }
    }
}

/// Global playback state signal
pub static VOICE_PLAYBACK: GlobalSignal<VoicePlaybackState> =
    Signal::global(VoicePlaybackState::default);

/// Pause the currently playing voice message
pub fn pause_voice_message() {
    let mut state = VOICE_PLAYBACK.write();
    state.currently_playing = None;
}

/// Toggle play/pause for a specific voice message.
/// Automatically pauses background music playback (`music_player::pause_if_playing`)
/// whenever a voice message starts playing so audio streams never collide.
pub fn toggle_voice_message(event_id: EventId) {
    let starting = VOICE_PLAYBACK.peek().currently_playing != Some(event_id);
    if starting
        && let Some(port) = nostrblue_core::lifecycle::playback_port()
    {
        port.pause();
    }
    let mut state = VOICE_PLAYBACK.write();
    if state.currently_playing == Some(event_id) {
        state.currently_playing = None;
    } else {
        state.currently_playing = Some(event_id);
        state.current_time = 0.0;
    }
}

/// Cycle playback rate across `1.0 → 1.5 → 2.0 → 1.0` and return the new rate.
pub fn cycle_playback_rate() -> f64 {
    let cur = VOICE_PLAYBACK.peek().playback_rate;
    let next = if (cur - 1.0).abs() < 0.05 {
        1.5
    } else if (cur - 1.5).abs() < 0.05 {
        2.0
    } else {
        1.0
    };
    VOICE_PLAYBACK.write().playback_rate = next;
    next
}

/// Format playback rate pill label (`1×`, `1.5×`, `2×`).
pub fn format_playback_rate(rate: f64) -> &'static str {
    if (rate - 1.5).abs() < 0.05 {
        "1.5×"
    } else if (rate - 2.0).abs() < 0.05 {
        "2×"
    } else {
        "1×"
    }
}

/// Check if a specific voice message is currently playing
pub fn is_playing(event_id: &EventId) -> bool {
    VOICE_PLAYBACK.read().currently_playing.as_ref() == Some(event_id)
}

/// Update current playback time
pub fn set_current_time(time: f64) {
    VOICE_PLAYBACK.write().current_time = time;
}

/// Update duration
pub fn set_duration(duration: f64) {
    VOICE_PLAYBACK.write().duration = duration;
}

/// Format time as M:SS
pub fn format_time(seconds: f64) -> String {
    if seconds.is_nan() || seconds < 0.0 {
        return "0:00".to_string();
    }
    let mins = (seconds / 60.0).floor() as u32;
    let secs = (seconds % 60.0).floor() as u32;
    format!("{}:{:02}", mins, secs)
}
