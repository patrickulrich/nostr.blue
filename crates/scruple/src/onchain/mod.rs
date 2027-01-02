//! Scruple L1 On-Chain Wallet: deterministic SQIsign HD keys (`scruple-hd-v1`),
//! canonical LEB128 transaction codec/signing/FSS-RBF (`TxBump`), deterministic
//! coin selection with UTXO freezing, batched `scruple-electrum` JSON-RPC 2.0 sync,
//! and encrypted on-chain wallet state.

pub mod coin_selection;
pub mod electrum;
pub mod fees;
pub mod hd;
pub mod multisig;
pub mod multisig_qr;
pub mod state;
pub mod tx;

pub use coin_selection::{
    estimate_single_sig_tx_bytes, outpoint_key, select_coins, select_coins_send_max,
    select_coins_with_control, select_max_fitting_coins, CoinSelectionResult, MaxFittingSelection,
    SpendableUtxo, MAX_STANDARD_TX_OUTPUTS, SINGLE_SIG_AUTH_BYTES,
};
pub use electrum::{
    verify_tx_merkle_inclusion, AddressHistoryEntry, BlockHeaderSummary, ChainTipInfo,
    DoubleSpendProofSummary, ElectrumBroadcastResult, ElectrumBumpResult, ElectrumClient,
    L1PaymentVerification, TxMerkleProof, VerboseTransaction, VerboseTxOutput,
};
pub use fees::{
    is_high_fee, FeeHistogramEntry, FeeRatePresets, HIGH_FEE_ABSOLUTE_GRAINS,
    MAX_AUTO_FEE_MULTIPLIER, QUIET_MEMPOOL_BYTES,
};
pub use hd::{
    derive_l1_keypair, derive_multisig_child_seed, derive_multisig_keypair, derive_multisig_pubkey,
    DerivedL1Address, HD_GAP_LIMIT,
};
pub use multisig::{
    compute_vault_backup_checksum, vault_security_code, CosignerRole, MultisigCosigner,
    MultisigDescriptor, MultisigVault, MultisigVaultSummary, PartialInput, PartialSig, PartialTx,
    PartialTxInspection, PartialTxOutputInspection, PartialTxSigProgress, VaultBackupConfig,
    MAX_PARTIAL_TX_FILE_BYTES, MAX_PARTIAL_TX_SIGNATURES, VAULT_BACKUP_FORMAT_V1,
};
pub use state::{
    validate_electrum_url, L1BalanceSummary, L1FeeEstimate, OnChainSendResult, OnChainWalletState,
    PendingBroadcastTx, PendingTxStatus, ScrupleOnChainEngine,
};
pub use tx::{
    build_and_sign_rbf_bump, build_and_sign_rbf_topup_bump, build_and_sign_single_sig_tx,
    expected_genesis_hash, rbf_required_fee, rbf_shrink_sighash, sign_message_checked,
    validate_compact_target_bits, verify_block_header_hex, OutPoint, Output, RbfShrinkProof,
    SingleSigInputSpec, Transaction, TxAuth, TxBump, Utxo, BLOCK_HEADER_BYTES, BLOCK_VERSION,
    MAX_RBF_SHRINK_PROOFS, MAX_TX_BUMP_LEN, MAX_TX_IO, MAX_TX_SIZE,
};
