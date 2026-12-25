//! Scruple L1 On-Chain Wallet: deterministic SQIsign HD keys (`scruple-hd-v1`),
//! canonical LEB128 transaction codec/signing/FSS-RBF (`TxBump`), deterministic
//! coin selection with UTXO freezing, batched `scruple-electrum` JSON-RPC 2.0 sync,
//! and encrypted on-chain wallet state.

pub mod coin_selection;
pub mod electrum;
pub mod fees;
pub mod hd;
pub mod state;
pub mod tx;

pub use coin_selection::{
    estimate_single_sig_tx_bytes, outpoint_key, select_coins, select_coins_send_max,
    CoinSelectionResult, SpendableUtxo, MAX_STANDARD_TX_OUTPUTS, SINGLE_SIG_AUTH_BYTES,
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
pub use hd::{derive_l1_keypair, DerivedL1Address, HD_GAP_LIMIT};
pub use state::{
    L1BalanceSummary, L1FeeEstimate, OnChainSendResult, OnChainWalletState, PendingBroadcastTx,
    ScrupleOnChainEngine,
};
pub use tx::{
    build_and_sign_rbf_bump, build_and_sign_single_sig_tx, rbf_shrink_sighash, OutPoint, Output,
    RbfShrinkProof, SingleSigInputSpec, Transaction, TxAuth, TxBump, Utxo, MAX_RBF_SHRINK_PROOFS,
    MAX_TX_IO, MAX_TX_SIZE,
};
