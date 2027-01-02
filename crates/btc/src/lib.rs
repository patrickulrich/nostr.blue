//! `nostrblue-btc` — Cross-platform pure-Rust Dual Bitcoin L1 Wallet Engine.
//!
//! Powers BOTH self-custodial Bitcoin L1 sub-wallets in `nostr.blue`:
//! 1. **Funding Key SegWit Wallet (`m/84'/0'/0'/{0|1}/{i}`, P2WPKH `bc1q…` ONLY)**:
//!    - Intentionally excludes BIP-86 / Taproot on the Funding Key so unspent UTXOs keep
//!      their public keys hidden behind HASH160.
//!    - Gap-limit 20 discovery across BOTH external (`0`) and internal change (`1`) chains
//!      with strict address rotation and spent-address reuse warnings.
//! 2. **NIP-BC Nostr-Key Taproot Wallet (BIP-341 `bc1p…`)**:
//!    - Deterministic key-path-only Taproot address derived from the user's Nostr identity key.
//!    - Supports watch-only PSBT export (NIP-55 / external signer) AND local Schnorr signing,
//!      plus 1-click sweep from NIP-BC Taproot into Funding Key SegWit (`bc1q…`).
//!
//! Also includes:
//! - Pure-Rust BIP-352 Silent Payments sender supporting both P2WPKH and P2TR inputs
//!   (including double even-y normalization on Taproot inputs)
//! - Zero-trust hardened BIP-174 PSBT inspector, verifier, signer, and finalizer
//! - Exact dummy-signed `Transaction::vsize()` fee calculation, sub-dust change absorption,
//!   strict `FEE_ABOVE_PREVIEW` spike guard, write-ahead `SpendLockTable`, RBF, and CPFP
//! - Trait-based `EsploraClient` (injects caller's proxy-aware HTTP client; never constructs raw clients)
//! - Multi-recipient NIP-BC `OnchainZapSplitter` enforcing script-aware dust floors
//! - ChaCha20-Poly1305 AEAD (`NBL1`) encrypted vault state persistence

pub mod esplora;
pub mod hd;
pub mod psbt;
pub mod silent_payments;
pub mod taproot;
pub mod tx;
pub mod vault;
pub mod zap_splitter;

use thiserror::Error;

/// Structured error type for `nostrblue-btc`.
#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum BtcError {
    #[error("Invalid BIP-39 mnemonic: {0}")]
    InvalidMnemonic(String),
    #[error("Invalid Bitcoin address: {0}")]
    InvalidAddress(String),
    #[error("Invalid key material: {0}")]
    InvalidKey(String),
    #[error("Invalid PSBT: {0}")]
    InvalidPsbt(String),
    #[error("PSBT verification failed: {0}")]
    PsbtVerificationFailed(String),
    #[error("Invalid transaction: {0}")]
    InvalidTransaction(String),
    #[error("Insufficient funds: need {needed_sats} sats, have {available_sats} sats")]
    InsufficientFunds {
        needed_sats: u64,
        available_sats: u64,
    },
    #[error("Output amount {amount_sats} sats is below dust floor {dust_floor_sats} sats")]
    DustOutput {
        amount_sats: u64,
        dust_floor_sats: u64,
    },
    #[error("FEE_ABOVE_PREVIEW: actual fee {actual_fee_sats} sats exceeds approved preview {preview_fee_sats} sats")]
    FeeAbovePreview {
        preview_fee_sats: u64,
        actual_fee_sats: u64,
    },
    #[error("Fee {fee_sats} sats exceeds configured safety ceiling {max_fee_sats} sats")]
    FeeAboveCeiling { fee_sats: u64, max_fee_sats: u64 },
    #[error("Silent Payment error: {0}")]
    SilentPayment(String),
    #[error("Esplora transport error: {0}")]
    Transport(String),
    #[error("Resource not found on Esplora: {0}")]
    NotFound(String),
    #[error("Broadcast outcome ambiguous for {txid}: {reason}")]
    BroadcastAmbiguous { txid: String, reason: String },
    #[error("Transaction rejected by network: {0}")]
    BroadcastRejected(String),
    #[error("Watch-only wallet cannot sign locally")]
    WatchOnlyCannotSign,
    #[error("UTXO is currently locked by an in-flight transaction: {0}")]
    UtxoLocked(String),
    #[error("Cryptographic error: {0}")]
    Crypto(String),
    #[error("Vault storage error: {0}")]
    Storage(String),
    #[error("Invalid argument: {0}")]
    InvalidArgument(String),
}

pub type BtcResult<T> = Result<T, BtcError>;

pub use esplora::{
    BroadcastOutcome, DiscoveryScanResult, EsploraClient, EsploraHttpTransport, EsploraMerkleProof,
    EsploraTx, EsploraTxStatus, EsploraTxVin, EsploraTxVout, EsploraUtxo, FeeRateEstimates,
    OnchainZapVerification, TxLookupStatus, DEFAULT_ESPLORA_ENDPOINTS,
};
#[cfg(not(target_arch = "wasm32"))]
pub use esplora::ReqwestEsploraTransport;
pub use hd::{
    Bip84AddressBookState, Bip84Chain, Bip84WalletKeys, DerivedBip84Address,
    BIP84_CHANGE_CHAIN, BIP84_EXTERNAL_CHAIN, DEFAULT_GAP_LIMIT,
};
pub use psbt::{
    combine_signed_psbt_with_expected, decode_psbt_any, encode_psbt_base64, encode_psbt_hex,
    finalize_psbt, inspect_and_verify_psbt, resolve_input_prev_txout, sign_psbt, PsbtVerifyPolicy,
    VerifiedOutputDerivation, VerifiedPsbtInput, VerifiedPsbtOutput, VerifiedPsbtSummary,
};
pub use silent_payments::{
    decode_silent_payment_address, derive_silent_payment_outputs, encode_silent_payment_address,
    DerivedSilentPaymentOutput, SilentPaymentInputKey, SilentPaymentInputKeyKind,
    SilentPaymentOutpoint, SilentPaymentRecipient, SilentPaymentTarget,
};
pub use taproot::{
    derive_nostr_taproot_address, derive_nostr_taproot_output_key,
    derive_nostr_taproot_script_pubkey, NipBcSignerMode, NipBcTaprootKey, NipBcTaprootWatchOnly,
};
pub use tx::{
    build_cpfp_bump, build_rbf_bump, build_send_plan, build_sweep_plan, build_sweep_tx,
    dust_floor_for_script, scan_and_sweep_legacy_mnemonic, sign_and_finalize_send_plan, BtcUtxo,
    LegacyMnemonicSweepResult, PlannedOutput, SendPlanPreview, SendRecipient, SignedBtcTx,
    SpendLockEntry, SpendLockTable, UtxoDerivation, WalletMode, DUST_P2PKH_SATS, DUST_P2SH_SATS,
    DUST_P2TR_SATS, DUST_P2WPKH_SATS, DUST_P2WSH_SATS,
};
pub use vault::{
    open_nipbc_vault_preserving_metadata, open_vault_json, seal_vault_json, BtcTxDirection,
    BtcTxHistoryEntry, BtcVaultState, BtcVaultStorage, NipbcVaultLoadOutcome,
};
pub use zap_splitter::{
    OnchainZapSplitAllocation, OnchainZapSplitPlan, OnchainZapSplitRecipient, OnchainZapSplitter,
    SplitAddressKind, CONSERVATIVE_SPLIT_DUST_FLOOR_SATS,
};
