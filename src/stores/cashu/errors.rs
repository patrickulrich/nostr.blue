//! Cashu wallet error types
//!
//! Typed error handling for better context preservation and error matching.
use cdk::Error as CdkError;
use std::fmt;

/// Cashu wallet error type
#[derive(Debug)]
pub enum CashuWalletError {
    MintConnection {
        mint_url: String,
        message: String,
    },
    QuoteFailed {
        message: String,
    },
    Database(String),
    Cdk(CdkError),
}
impl fmt::Display for CashuWalletError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MintConnection { mint_url, message } => {
                write!(f, "Failed to connect to mint {}: {}", mint_url, message)
            }
            Self::QuoteFailed { message } => write!(f, "Quote failed: {}", message),
            Self::Database(msg) => write!(f, "Database error: {}", msg),
            Self::Cdk(err) => write!(f, "CDK error: {}", err),
        }
    }
}
impl std::error::Error for CashuWalletError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Cdk(err) => Some(err),
            _ => None,
        }
    }
}
impl From<CdkError> for CashuWalletError {
    fn from(err: CdkError) -> Self {
        Self::Cdk(err)
    }
}
/// Result type alias for cashu wallet operations
pub type CashuResult<T> = Result<T, CashuWalletError>;
/// Helper function to check if a CDK error indicates tokens are already spent
pub fn is_token_already_spent_error(error: &CdkError) -> bool {
    match error {
        CdkError::TokenAlreadySpent => true,
        CdkError::TokenPending => true,
        _ => is_token_spent_error_string(&error.to_string()),
    }
}
/// Helper function to check if an error message indicates tokens are already spent
pub fn is_token_spent_error_string(error_msg: &str) -> bool {
    let msg = error_msg.to_lowercase();
    msg.contains("already spent")
        || msg.contains("already redeemed")
        || msg.contains("token pending")
}
/// Helper function to check if an error message indicates insufficient funds
pub fn is_insufficient_funds_error_string(error_msg: &str) -> bool {
    error_msg.to_lowercase().contains("insufficient")
}
/// Helper function to check if a CDK error indicates P2PK unlock failure
pub fn is_p2pk_unlock_error(error: &CdkError) -> bool {
    match error {
        CdkError::P2PKConditionsNotMet(_) => true,
        CdkError::NUT11(_) => true,
        CdkError::SignatureMissingOrInvalid => true,
        _ => {
            let msg = error.to_string().to_lowercase();
            msg.contains("p2pk")
                || msg.contains("spending conditions not met")
                || msg.contains("signature missing or invalid")
        }
    }
}
