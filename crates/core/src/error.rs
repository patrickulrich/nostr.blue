//! Application-wide typed domain error hierarchy for nostr.blue.
use thiserror::Error;

/// Convenience type alias for Results using [`NostrBlueError`].
pub type Result<T> = core::result::Result<T, NostrBlueError>;

/// Application-wide typed error enum for store and service boundaries.
#[derive(Debug, Error)]
#[allow(dead_code)] // Variants form the shared domain error contract across feature graphs.
pub enum NostrBlueError {
    #[error("Not authenticated")]
    NotAuthenticated,
    #[error("Signer not available")]
    SignerNotAvailable,
    #[error("Nostr client not initialized")]
    ClientNotInitialized,
    #[error("Nostr client error: {0}")]
    NostrClient(#[from] nostr_sdk::error::Error),
    #[error("Event builder error: {0}")]
    EventBuilder(#[from] nostr::error::Error),
    #[error("No relays configured")]
    NoRelaysConfigured,
    #[error("Relay connection failed: {0}")]
    RelayConnectionFailed(String),
    #[error("Profile not found: {0}")]
    ProfileNotFound(String),
    #[error("Not found: {0}")]
    NotFound(String),
    #[error("Validation error: {0}")]
    Validation(String),
    #[error("Network error: {0}")]
    Network(String),
    #[error("Publish failed: {0}")]
    Publish(String),
    #[error("Decryption failed: {0}")]
    Decryption(String),
    #[error("Payment error: {0}")]
    Payment(String),
    #[error("Operation timed out: {0}")]
    Timeout(String),
    #[error("Storage error: {0}")]
    StorageError(String),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Other(String),
}

impl From<String> for NostrBlueError {
    fn from(s: String) -> Self {
        NostrBlueError::Other(s)
    }
}

impl From<&str> for NostrBlueError {
    fn from(s: &str) -> Self {
        NostrBlueError::Other(s.to_string())
    }
}
