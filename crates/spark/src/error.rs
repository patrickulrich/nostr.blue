//! Typed error surface for `nostrblue-spark`.

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub type SparkResult<T> = Result<T, SparkError>;

#[derive(Debug, Error, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

    #[error("Send quote expired or parameters changed: {0}")]
    QuoteExpired(String),

    #[error("Spark SDK error: {0}")]
    Sdk(String),
}

impl SparkError {
    /// Returns `true` strictly for typed errors guaranteed to fail before any
    /// payment transfer is submitted to Spark operators.
    pub fn is_definite_pre_send(&self) -> bool {
        matches!(
            self,
            Self::InvalidMnemonic(_)
                | Self::InvalidInput(_)
                | Self::MissingApiKey
                | Self::NotConnected
                | Self::InsufficientFunds(_)
                | Self::UnsupportedMethod(_)
                | Self::DustWithdraw
                | Self::QuoteExpired(_)
        )
    }
}

#[cfg(feature = "sdk")]
impl From<breez_sdk_spark::SdkError> for SparkError {
    fn from(err: breez_sdk_spark::SdkError) -> Self {
        match err {
            breez_sdk_spark::SdkError::InsufficientFunds { .. } => {
                SparkError::InsufficientFunds(err.to_string())
            }
            breez_sdk_spark::SdkError::InvalidInput(_)
            | breez_sdk_spark::SdkError::InvalidUuid(_) => SparkError::InvalidInput(err.to_string()),
            other => SparkError::Sdk(other.to_string()),
        }
    }
}
