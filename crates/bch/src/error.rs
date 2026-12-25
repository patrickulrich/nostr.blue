//! Structured error types for `nostrblue-bch`.

pub type BchResult<T> = Result<T, BchError>;

#[derive(Debug, Clone, thiserror::Error)]
pub enum BchError {
    #[error("network transport error: {0}")]
    Transport(String),

    #[error("broadcast rejected by Fulcrum (code {code:?}): {message}")]
    BroadcastRejected {
        code: Option<i64>,
        message: String,
    },

    #[error("broadcast outcome ambiguous (transaction may already be in mempool): {0}")]
    BroadcastAmbiguous(String),

    #[error("insufficient spendable BCH: available {available} sats, required {required} sats")]
    InsufficientFunds { available: u64, required: u64 },

    #[error("output amount {amount} sats is below BCH dust floor ({dust_floor} sats)")]
    DustOutput { amount: u64, dust_floor: u64 },

    #[error("computed fee {fee} sats exceeds safe ceiling ({max_fee} sats for {tx_bytes} bytes)")]
    FeeCeilingExceeded {
        fee: u64,
        max_fee: u64,
        tx_bytes: usize,
    },

    #[error("invalid Bitcoin Cash address: {0}")]
    InvalidAddress(String),

    #[error("CashTokens UTXO quarantined and cannot be spent by plain BCH flows: {0}")]
    CashTokensProtected(String),

    #[error("cryptographic error: {0}")]
    Crypto(String),

    #[error("encrypted storage error: {0}")]
    Storage(String),

    #[error("Fulcrum RPC error ({method}): {message}")]
    Electrum {
        method: String,
        code: Option<i64>,
        message: String,
    },

    #[error("Fulcrum server failed BCH block 792,772 checkpoint: {0}")]
    CheckpointMismatch(String),

    #[error("invalid transaction or proof: {0}")]
    InvalidTx(String),

    #[error("invalid argument: {0}")]
    InvalidArgument(String),
}

impl BchError {
    /// Returns `true` iff this error represents a definite pre-mempool rejection where the
    /// transaction was NOT accepted and a 1x UTXO refresh-and-retry is safe.
    ///
    /// Returns `false` for `BroadcastAmbiguous`, transport drops, timeouts, or `already in mempool`.
    pub fn is_retryable_mempool_conflict(&self) -> bool {
        match self {
            Self::BroadcastRejected { code, message } => {
                is_retryable_conflict_message(*code, message)
            }
            Self::Electrum {
                method,
                code,
                message,
            } if method == "blockchain.transaction.broadcast" => {
                is_retryable_conflict_message(*code, message)
            }
            _ => false,
        }
    }
}

/// Classify a Fulcrum broadcast error message into definite pre-mempool UTXO conflict vs
/// already-accepted / non-retryable rejection.
pub fn is_retryable_conflict_message(code: Option<i64>, msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("already in block chain")
        || lower.contains("txn-already-in-mempool")
        || lower.contains("txn-already-known")
    {
        return false;
    }
    lower.contains("txn-mempool-conflict")
        || lower.contains("missing inputs")
        || lower.contains("bad-txns-inputs-missingorspent")
        || lower.contains("bad-txns-inputs-spent")
        || code == Some(18)
        || lower.contains("code 18")
        || lower.contains("code: 18")
}
