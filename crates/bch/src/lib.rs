//! `nostrblue-bch` — Cross-platform pure-Rust Bitcoin Cash (`BCH`) wallet engine.
//!
//! Combines:
//! - Standard BIP-44 (`m/44'/145'/0'/{0|1}/{i}`) HD key derivation rooted in `nostr.blue`'s
//!   Unified BIP-39 Funding Key (compatible with Electron Cash, Selene, Paytaca, Bitcoin.com)
//! - Exact BIP-143 `SIGHASH_ALL | SIGHASH_FORKID` (`0x41`) + Low-S DER ECDSA signing
//! - Lossless raw-tx hex parsing (`u64` satoshis, never `f64`) + defense-in-depth CashTokens
//!   quarantine (`token_data` AND `scriptPubKey[0] == 0xef`)
//! - Byte-accurate multi-input fee math, `Send Max`, 1-click UTXO consolidation, and
//!   compressed/uncompressed WIF + external mnemonic sweeping
//! - Electrum Cash / Fulcrum JSON-RPC 1.4/1.5 client with post-fork block `792,772` SHA256d
//!   checkpoint verification, 0-conf DSProof detection, and SPV Merkle inclusion verification
//! - ChaCha20-Poly1305 AEAD (`NBB1`) encrypted local persistence

pub mod coin_selection;
pub(crate) mod crypto_envelope;
pub mod error;
pub mod fulcrum;
pub mod hd;
pub mod state;
pub mod traits;
pub mod tx;

pub use coin_selection::{
    estimate_tx_bytes, filter_spendable_utxos, outpoint_key, select_coins,
    select_coins_for_consolidation, select_coins_send_max, validate_fee_ceiling,
    CoinSelectionResult, SpendableUtxo, DEFAULT_MIN_FEE_PER_BYTE, MAINNET_COINBASE_MATURITY,
    MAX_CONSOLIDATION_INPUTS, MAX_SAFE_FEE_PER_BYTE, P2PKH_COMPRESSED_INPUT_BYTES,
    P2PKH_OUTPUT_BYTES, P2PKH_UNCOMPRESSED_INPUT_BYTES, UTXO_CONSOLIDATION_HINT_THRESHOLD,
};
pub use error::{is_retryable_conflict_message, BchError, BchResult};
pub use fulcrum::{
    decode_block_header, verify_spv_merkle_inclusion, BchDsProof, BchMerkleProof, BlockHeaderInfo,
    FulcrumClient, FulcrumHandshake, FulcrumHistoryRow, FulcrumUtxoRow, BCH_CHECKPOINT_HASH,
    BCH_CHECKPOINT_HEIGHT, CURATED_FULCRUM_MAINNET_SERVERS,
};
pub use hd::{
    decode_wif, derive_account_xpub, derive_bch_address, derive_bch_signing_key,
    derive_first_receive_address, mnemonic_to_seed, BchChain, BchDerivationScheme, BchNetwork,
    DecodedWif, DerivedBchAddress, HD_GAP_LIMIT,
};
pub use nostrblue_protocol::bch_tips::{
    BCH_DUST_FLOOR_SATS, BCH_SATS_PER_BCH, DEFAULT_BCH_EXPLORER_URL,
};
pub use state::{
    verify_payment_to_address, BchBalanceSummary, BchFeeEstimate, BchHistoryEntry,
    BchOutputRecipient, BchPaymentVerification, BchProjectedSnapshot, BchSendResult,
    BchWalletEngine, BchWalletState, PendingBroadcastBchTx, PendingTxStatus, StrandedTipReceipt,
};
pub use traits::{BchClock, BchFulcrumTransport, BchRpcRequest, BchStorage};
pub use tx::{
    build_and_sign_p2pkh_tx, compute_txid_hex, encode_op_return_script, extract_op_return_data,
    parse_raw_tx, parse_raw_tx_hex, strip_cashtokens_prefix, ParsedRawTx, ParsedTxInput,
    ParsedTxOutput, SignedBchTx, SigningInputSpec, TxOutputSpec, BCH_SEQUENCE_LOCKTIME,
    BCH_SIGHASH_ALL_FORKID, CASHTOKENS_PREFIX_BYTE, MAX_OP_RETURN_DATA_BYTES, MIN_BCH_TX_BYTES,
};
