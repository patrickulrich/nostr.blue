//! Hosted Lightning Address management (`username@breez.tips` or configured
//! `lnurl_domain`) including key-to-key username transfer authorization.

use breez_sdk_spark::{
    AuthorizeTransferRequest, BreezSdk, CheckLightningAddressRequest, ClaimTransferRequest,
    RegisterLightningAddressRequest,
};

use crate::error::{SparkError, SparkResult};
use crate::models::{SparkLightningAddress, SparkTransferAuth};

fn validate_lightning_address_username(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return Err("Username cannot be empty".to_string());
    }
    if trimmed.len() > 64 {
        return Err("Username must be at most 64 characters".to_string());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err("Use only lowercase letters, numbers, '.', '_', or '-'".to_string());
    }
    let first = trimmed.as_bytes()[0];
    let last = trimmed.as_bytes()[trimmed.len() - 1];
    if !first.is_ascii_alphanumeric() || !last.is_ascii_alphanumeric() {
        return Err("Username must start and end with a letter or number".to_string());
    }
    if trimmed.contains("..") {
        return Err("Username cannot contain consecutive dots".to_string());
    }
    Ok(trimmed)
}

/// Fetch the wallet's currently registered hosted Lightning Address, if any.
pub async fn get_lightning_address(sdk: &BreezSdk) -> SparkResult<Option<SparkLightningAddress>> {
    let info = sdk.get_lightning_address().await?;
    Ok(info.map(SparkLightningAddress::from))
}

/// Check whether `username` is available to register on the configured LNURL domain.
pub async fn check_available(sdk: &BreezSdk, username: &str) -> SparkResult<bool> {
    let valid = validate_lightning_address_username(username).map_err(SparkError::InvalidInput)?;
    let available = sdk
        .check_lightning_address_available(CheckLightningAddressRequest { username: valid })
        .await?;
    Ok(available)
}

/// Register a hosted Lightning Address (`<username>@<lnurl_domain>`).
pub async fn register_lightning_address(
    sdk: &BreezSdk,
    username: &str,
    description: Option<String>,
) -> SparkResult<SparkLightningAddress> {
    let valid = validate_lightning_address_username(username).map_err(SparkError::InvalidInput)?;
    let desc = description
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let info = sdk
        .register_lightning_address(RegisterLightningAddressRequest {
            username: valid,
            description: desc,
        })
        .await?;
    Ok(SparkLightningAddress::from(info))
}

/// Unregister this wallet's hosted Lightning Address.
pub async fn delete_lightning_address(sdk: &BreezSdk) -> SparkResult<()> {
    sdk.delete_lightning_address().await?;
    Ok(())
}

/// Authorize transferring the currently registered Lightning Address to another
/// Spark wallet's compressed identity public key (e.g. during standalone → 24-word migration).
pub async fn authorize_transfer(
    sdk: &BreezSdk,
    transferee_pubkey: &str,
) -> SparkResult<SparkTransferAuth> {
    let auth = sdk
        .authorize_lightning_address_transfer(AuthorizeTransferRequest {
            transferee_pubkey: transferee_pubkey.trim().to_string(),
        })
        .await?;
    Ok(SparkTransferAuth::from(auth))
}

/// Claim a Lightning Address transfer authorized by the previous wallet key.
pub async fn claim_transfer(
    sdk: &BreezSdk,
    authorization: SparkTransferAuth,
    description: Option<String>,
) -> SparkResult<SparkLightningAddress> {
    let info = sdk
        .claim_lightning_address_transfer(ClaimTransferRequest {
            authorization: authorization.into(),
            description: description
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        })
        .await?;
    Ok(SparkLightningAddress::from(info))
}
