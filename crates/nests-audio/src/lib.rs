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
