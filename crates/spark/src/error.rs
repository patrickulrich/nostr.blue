//! Typed error surface for `nostrblue-spark`.

use thiserror::Error;

pub type SparkResult<T> = Result<T, SparkError>;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum SparkError {
    #[error("Invalid BIP-39 recovery phrase: {0}")]
    InvalidMnemonic(String),

    #[error("Invalid input: {0}")]
    InvalidInput(String),

    #[error("Missing Breez API key for Spark Mainnet")]
    MissingApiKey,

    #[error("Spark wallet is not connected")]
    NotConnected,

    #[error("Spark encryption/decryption failed: {0}")]
    Crypto(String),

    #[error("Spark storage error: {0}")]
    Storage(String),

    #[error("Insufficient Spark balance: {0}")]
    InsufficientFunds(String),

    #[error("Unsupported payment destination: {0}")]
    UnsupportedMethod(String),

    #[error("Balance is too small to cover the on-chain exit fee")]
    DustWithdraw,

    #[error("Spark SDK error: {0}")]
    Sdk(String),
}

#[cfg(feature = "sdk")]
impl From<breez_sdk_spark::SdkError> for SparkError {
    fn from(err: breez_sdk_spark::SdkError) -> Self {
        let msg = err.to_string();
        let lower = msg.to_ascii_lowercase();
        if lower.contains("insufficient") {
            SparkError::InsufficientFunds(msg)
        } else if matches!(err, breez_sdk_spark::SdkError::InvalidInput(_)) {
            SparkError::InvalidInput(msg)
        } else {
            SparkError::Sdk(msg)
        }
    }
}
