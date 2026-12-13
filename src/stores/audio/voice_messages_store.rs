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
}
impl Default for VoicePlaybackState {
    fn default() -> Self {
        Self {
            currently_playing: None,
            current_time: 0.0,
            duration: 0.0,
            volume: 0.8,
            is_muted: false,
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
/// Toggle play/pause for a specific voice message
pub fn toggle_voice_message(event_id: EventId) {
    let mut state = VOICE_PLAYBACK.write();
    if state.currently_playing == Some(event_id) {
        state.currently_playing = None;
    } else {
        state.currently_playing = Some(event_id);
        state.current_time = 0.0;
    }
}
/// Check if a specific voice message is currently playing
#[cfg(feature = "web")]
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
