//! Structured error types for `nostrblue-scruple`.

use crate::traits::TransportError;

pub type ScrupleResult<T> = Result<T, ScrupleError>;

#[derive(Debug, Clone, thiserror::Error)]
pub enum ScrupleError {
    #[error("network transport error: {0}")]
    Transport(String),

    #[error("browser CORS blocked request to {url}: {detail}")]
    CorsBlocked { url: String, detail: String },

    #[error("federation API error (HTTP {status}, code {code}): {detail}")]
    Api {
        status: u16,
        code: u32,
        detail: String,
    },

    #[error("mint claim authentication failed (code 1007): {0}")]
    MintAuthFailed(String),

    #[error("legacy unbound mint quote cannot be claimed with SQIsign signature: {0}")]
    LegacyUnboundQuote(String),

    #[error("invalid federation metadata: {0}")]
    InvalidFederation(String),

    #[error("unknown federation: {0}")]
    UnknownFederation(String),

    #[error("invalid ML-DSA-65 guardian attestation: {0}")]
    InvalidAttestation(String),

    #[error("invalid Merkle subtree proof: {0}")]
    InvalidSubtree(String),

    #[error("insufficient funds: available {available} grains, required {required} grains")]
    InsufficientFunds { available: u64, required: u64 },

    #[error("amount {amount} grains is below dust floor ({dust_floor} grains)")]
    DustOutput { amount: u64, dust_floor: u64 },

    #[error("federation soft balance cap exceeded ({current} + {incoming} > {cap} grains)")]
    SoftBalanceCapExceeded {
        current: u64,
        incoming: u64,
        cap: u64,
    },

    #[error("cryptographic error: {0}")]
    Crypto(String),

    #[error("HTLC error: {0}")]
    Htlc(String),

    #[error("encrypted storage error: {0}")]
    Storage(String),

    #[error("STARK prover error: {0}")]
    Prover(String),

    #[error("electrum RPC error ({method}): {message}")]
    Electrum {
        method: String,
        code: Option<i64>,
        message: String,
    },

    #[error("network mismatch: expected {expected}, got {actual}")]
    NetworkMismatch { expected: String, actual: String },

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("invalid response: {0}")]
    InvalidResponse(String),

    /// Post-WAL network timeout, 5xx, or dropped response where funds are locked in
    /// `PendingSend` / `PendingOutgoing` and the server may have committed the operation.
    /// Callers MUST NOT auto-retry (Payment Coordinator Safety Invariant #3).
    #[error("ambiguous post-submit outcome (do NOT auto-retry): {detail}")]
    OutcomeAmbiguous {
        detail: String,
        recovery_ref: Option<String>,
    },
}

impl ScrupleError {
    pub fn is_ambiguous(&self) -> bool {
        matches!(self, Self::OutcomeAmbiguous { .. })
    }
}

impl From<TransportError> for ScrupleError {
    fn from(err: TransportError) -> Self {
        match err {
            TransportError::CorsBlocked { url, detail } => Self::CorsBlocked { url, detail },
            TransportError::Network(msg) | TransportError::Timeout(msg) => Self::Transport(msg),
        }
    }
}

impl From<scruple_cash_core::CoreError> for ScrupleError {
    fn from(err: scruple_cash_core::CoreError) -> Self {
        Self::Crypto(err.to_string())
    }
}
