//! Cashu wallet error types
//!
//! Typed error handling for better context preservation and error matching.
use nostrblue_protocol::cashu_types::CashuEngineError;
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
    Engine(String),
    Cdk(CashuEngineError),
}
impl fmt::Display for CashuWalletError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MintConnection { mint_url, message } => {
                write!(f, "Failed to connect to mint {}: {}", mint_url, message)
            }
            Self::QuoteFailed { message } => write!(f, "Quote failed: {}", message),
            Self::Database(msg) => write!(f, "Database error: {}", msg),
            Self::Engine(msg) => write!(f, "Cashu engine error: {}", msg),
            Self::Cdk(err) => write!(f, "CDK error: {}", err),
        }
    }
}
impl std::error::Error for CashuWalletError {}
impl From<CashuEngineError> for CashuWalletError {
    fn from(err: CashuEngineError) -> Self {
        Self::Cdk(err)
    }
}
/// Result type alias for cashu wallet operations
pub type CashuResult<T> = Result<T, CashuWalletError>;

/// Helper function to check if a Cashu engine error indicates tokens are permanently already spent.
pub fn is_token_already_spent_error(error: &CashuEngineError) -> bool {
    error.is_token_already_spent()
}

/// Helper function to check if a Cashu engine error indicates tokens are currently pending at the mint.
pub fn is_token_pending_error(error: &CashuEngineError) -> bool {
    error.is_token_pending()
}

/// Helper function to check if an error message indicates tokens are permanently already spent.
pub fn is_token_spent_error_string(error_msg: &str) -> bool {
    let msg = error_msg.to_lowercase();
    msg.contains("already spent") || msg.contains("already redeemed")
}

/// Helper function to check if an error message indicates tokens are transiently pending at the mint.
pub fn is_token_pending_error_string(error_msg: &str) -> bool {
    let msg = error_msg.to_lowercase();
    msg.contains("token pending")
        || msg.contains("proof pending")
        || msg.contains("token is pending")
}

/// Helper function to check if an error message indicates insufficient funds
pub fn is_insufficient_funds_error_string(error_msg: &str) -> bool {
    error_msg.to_lowercase().contains("insufficient")
}

/// Helper function to check if a Cashu engine error indicates P2PK unlock failure
pub fn is_p2pk_unlock_error(error: &CashuEngineError) -> bool {
    error.is_p2pk_unlock_error()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostrblue_protocol::cashu_types::CashuErrorKind;

    #[test]
    fn token_pending_is_not_classified_as_already_spent() {
        let pending = CashuEngineError::new(CashuErrorKind::TokenPending, "Token pending");
        let spent = CashuEngineError::new(CashuErrorKind::TokenAlreadySpent, "Token already spent");

        assert!(is_token_pending_error(&pending));
        assert!(!is_token_already_spent_error(&pending));

        assert!(is_token_already_spent_error(&spent));
        assert!(!is_token_pending_error(&spent));

        assert!(is_token_pending_error_string("Mint returned: Token pending"));
        assert!(!is_token_spent_error_string("Mint returned: Token pending"));
        assert!(is_token_spent_error_string("Token already spent"));
        assert!(is_token_spent_error_string("Proof already redeemed"));
    }
}
