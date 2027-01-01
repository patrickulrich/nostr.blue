//! Cross-platform Spark Bitcoin L2 + Lightning + Hosted Lightning Address wallet
//! engine for `nostr.blue`, wrapping `breez-sdk-spark` with unified `NBS2`
//! XChaCha20-Poly1305 encrypted persistence (backward-compatible with `NBS1`).
//!
//! When built without the `sdk` feature (main Web WASM bundle), only the tiny
//! SDK-free models, seed fingerprint helpers, `SparkBlobStore` trait, and
//! worker JSON-RPC protocol are compiled; the full `breez-sdk-spark` engine is
//! loaded lazily inside `/spark-worker.js` (`crates/spark-wasm`).

pub mod blob_store;
#[cfg(feature = "sdk")]
pub mod crypto_envelope;
#[cfg(feature = "sdk")]
pub mod engine;
pub mod error;
#[cfg(feature = "sdk")]
pub mod lightning_address;
pub mod models;
#[cfg(feature = "sdk")]
pub mod onchain;
#[cfg(feature = "sdk")]
pub mod payments;
pub mod rpc;
pub mod seed;
#[cfg(feature = "sdk")]
pub mod session_crypto;
#[cfg(feature = "sdk")]
pub mod storage;
pub mod tokens;
#[cfg(feature = "sdk")]
pub mod tree_store;

pub use blob_store::{InMemorySparkBlobStore, SparkBlobStore};
#[cfg(feature = "sdk")]
pub use engine::{derive_identity_pubkey_hex, SparkWalletEngine};
pub use error::{SparkError, SparkResult};
pub use models::{
    format_claim_deferred_max_fee, parse_claim_deferred_max_fee, resolve_maturity_cap_claim_result,
    SparkCheckRecoverFundsResult, SparkClaimDepositQuote, SparkClaimDepositQuoteOption,
    SparkCooperativeRecoveryFailure, SparkDepositMaxFee, SparkEventSummary, SparkExitStateExport,
    SparkExitStateImportResult, SparkExitTxStatus, SparkInitConfig, SparkLightningAddress,
    SparkNetwork, SparkOnchainSpeed, SparkParsedInput, SparkPayOutcome, SparkPaymentDirection,
    SparkPaymentKind, SparkPaymentRow, SparkPaymentStatus, SparkPaymentsPage,
    SparkPaymentsPageQuery, SparkPrepareRecoverFundsResult, SparkProxyConfig,
    SparkRecoverFundsResult, SparkRecoveryLeaf, SparkRecoveryMethod, SparkRecoverySelection,
    SparkRecoveryTransaction, SparkRecoveryTxKind, SparkRecoveryVerdict, SparkSendPreview,
    SparkSkippedLeaf, SparkTokenHolding, SparkTransferAuth, SparkUnclaimedDeposit,
    SparkWalletSnapshot, SparkWithdrawOutcome, SparkWithdrawQuote,
    DEFAULT_AUTO_CLAIM_MAX_SAT_PER_VBYTE, DEFAULT_AUTO_CLAIM_PROPORTIONAL_PPM,
    SPARK_INITIAL_PAYMENTS_PAGE_SIZE, SPARK_MAX_PAYMENTS_PAGE_SIZE,
};
pub use rpc::{
    SecretRpcString, SparkConnectRpc, SparkWorkerEvent, SparkWorkerRequest, SparkWorkerResponse,
};
pub use seed::{
    derive_seed_64, spark_seed_fingerprint_8hex, DEFAULT_LIGHTNING_PAY_TIMEOUT_SECS,
};
#[cfg(feature = "sdk")]
pub use storage::SparkStoreEngine;
pub use tokens::{format_token_amount, format_token_with_ticker};
#[cfg(feature = "sdk")]
pub use tree_store::{tree_store_blob_key, EncryptedSparkTreeStore};
pub use zeroize::Zeroizing;

/// Optional build-time Breez API key injected via `BREEZ_API_KEY` at compile time.
///
/// Returns `None` when built without a key (e.g., PR CI or keyless FOSS builds).
/// Never log or serialize this value.
pub fn build_time_api_key() -> Option<&'static str> {
    option_env!("BREEZ_API_KEY")
        .map(str::trim)
        .filter(|s| !s.is_empty())
}
