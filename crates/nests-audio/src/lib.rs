//! NIP-53 Nests audio connection state and desktop native MoQ/Opus/cpal engine.

#[cfg(feature = "native")]
pub mod native;

#[derive(Clone, Debug, PartialEq)]
pub enum ConnectionState {
    Disconnected,
    Connecting,
    Authenticating,
    Connected,
    Publishing,
    Error(String),
}

/// A selectable microphone input device reported by Web MediaDevices or desktop `cpal`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDeviceInfo {
    pub device_id: String,
    pub label: String,
}

/// Platform WebCodecs / audio capture capability summary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioCapabilities {
    /// Can decode incoming Opus audio frames (listening).
    pub can_listen: bool,
    /// Can capture & encode local microphone audio (speaking).
    pub can_speak: bool,
}

impl Default for AudioCapabilities {
    fn default() -> Self {
        Self {
            can_listen: true,
            can_speak: true,
        }
    }
}
