//! SDK-free BIP-39 seed derivation and deterministic fingerprint helpers.

use zeroize::Zeroizing;

use crate::error::{SparkError, SparkResult};

/// Default completion wait window when paying BOLT11 invoices over Spark/Lightning.
pub const DEFAULT_LIGHTNING_PAY_TIMEOUT_SECS: u32 = 30;

/// Derive the 64-byte BIP-39 seed from a validated 12- or 24-word mnemonic.
pub fn derive_seed_64(mnemonic: &str) -> SparkResult<Zeroizing<[u8; 64]>> {
    let normalized = mnemonic
        .split_whitespace()
        .map(|w| w.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    let words = normalized.split_whitespace().count();
    if words != 12 && words != 24 {
        return Err(SparkError::InvalidMnemonic(format!(
            "Expected 12 or 24 recovery words, got {words}"
        )));
    }
    let parsed = bip39::Mnemonic::parse_normalized(&normalized)
        .map_err(|e| SparkError::InvalidMnemonic(e.to_string()))?;
    Ok(Zeroizing::new(parsed.to_seed("")))
}

/// Compute a deterministic 8-hex seed fingerprint (`BLAKE3(seed)[..4]`) for
/// scoping local encrypted storage per wallet key without exposing the seed.
pub fn spark_seed_fingerprint_8hex(mnemonic: &str) -> SparkResult<String> {
    let seed = derive_seed_64(mnemonic)?;
    let hash = blake3::hash(seed.as_ref());
    let b = hash.as_bytes();
    Ok(format!("{:02x}{:02x}{:02x}{:02x}", b[0], b[1], b[2], b[3]))
}
