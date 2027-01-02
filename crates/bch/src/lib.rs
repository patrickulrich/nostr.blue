//! `nostrblue-bch` — Cross-platform pure-Rust Bitcoin Cash (`BCH`) wallet engine.
//!
//! Combines:
//! - Standard BIP-44 (`m/44'/145'/0'/{0|1}/{i}`) HD key derivation rooted in `nostr.blue`'s
//!   Unified BIP-39 Funding Key (standard BIP-39 / BIP-44 coin-type 145 interoperability)
//! - Exact BIP-143 `SIGHASH_ALL | SIGHASH_FORKID` (`0x41`) + Low-S DER ECDSA signing
//! - Lossless raw-tx hex parsing (`u64` satoshis, never `f64`) + defense-in-depth CashTokens
//!   quarantine (`token_data` AND `scriptPubKey[0] == 0xef`)
//! - Byte-accurate multi-input fee math, `Send Max`, 1-click UTXO consolidation, and
//!   compressed/uncompressed WIF + external mnemonic sweeping
//! - Electrum Cash / Fulcrum JSON-RPC 1.4/1.5 client with post-fork block `792,772` SHA256d
//!   checkpoint verification, 0-conf DSProof detection, and SPV Merkle inclusion verification
//! - ChaCha20-Poly1305 AEAD (`NBB1`) encrypted local persistence

pub mod asert;
pub mod coin_selection;
pub(crate) mod crypto_envelope;
pub mod error;
pub mod fulcrum;
pub mod hd;
pub mod headers;
pub mod schnorr;
pub mod state;
pub mod traits;
pub mod tx;
pub mod u256;

pub use asert::{
    calculate_asert_bits, next_bits_required, AsertParams, ASERT_HALF_LIFE, ASERT_IDEAL_SPACING,
    CHIPNET_ASERT_HALF_LIFE, MAINNET_ASERT_ANCHOR_BITS, MAINNET_ASERT_ANCHOR_HEIGHT,
    MAINNET_ASERT_ANCHOR_PARENT_TIME, POW_LIMIT_BITS, POW_LIMIT_BYTES_BE,
};
pub use coin_selection::{
    estimate_tx_bytes, estimate_tx_bytes_with_scheme, filter_spendable_utxos, outpoint_key,
    select_coins, select_coins_for_consolidation, select_coins_for_consolidation_with_scheme,
    select_coins_many, select_coins_many_with_scheme, select_coins_send_max,
    select_coins_send_max_with_scheme, select_coins_with_scheme, validate_fee_ceiling,
    BchSigScheme, CoinSelectionResult, SpendableUtxo, DEFAULT_MIN_FEE_PER_BYTE,
    MAINNET_COINBASE_MATURITY, MAX_CONSOLIDATION_INPUTS, MAX_SAFE_FEE_PER_BYTE,
    P2PKH_COMPRESSED_INPUT_BYTES, P2PKH_COMPRESSED_SCHNORR_INPUT_BYTES, P2PKH_OUTPUT_BYTES,
    P2PKH_UNCOMPRESSED_INPUT_BYTES, P2PKH_UNCOMPRESSED_SCHNORR_INPUT_BYTES,
    UTXO_CONSOLIDATION_HINT_THRESHOLD,
};
pub use error::{is_retryable_conflict_message, BchError, BchResult};
pub use fulcrum::{
    decode_block_header, decode_block_header_for_network, max_plausible_chain_tip,
    verify_spv_merkle_inclusion, BchDsProof, BchMerkleProof, BlockHeaderInfo,
    CheckpointHeaderProof, FulcrumClient, FulcrumHandshake, FulcrumHeadersChunk,
    FulcrumHistoryRow, FulcrumUtxoRow, VerboseTxStatus, BCH_CHECKPOINT_HASH,
    BCH_CHECKPOINT_HEIGHT, BCH_CHECKPOINT_RAW_HEADER_HEX, BCH_CHECKPOINT_TIME_SECS,
    CURATED_FULCRUM_MAINNET_SERVERS, LOCKTIME_HEIGHT_MAX, MAX_MAINNET_TARGET_BITS,
};
pub use hd::{
    decode_wif, derive_account_xpub, derive_bch_address, derive_bch_signing_key,
    derive_first_receive_address, mnemonic_to_seed, BchAccountDeriver, BchChain,
    BchDerivationScheme, BchNetwork, DecodedWif, DerivedBchAddress, HD_GAP_LIMIT,
};
pub use headers::{
    verify_header_checkpoint_proof, BchHeaderChain, BchSyncCheckpoint, HeaderPushOutcome,
    HEADER_BYTES, HEADER_CHUNK_BYTES, HEADER_CHUNK_LEN, MAX_FUTURE_BLOCK_TIME_SECS,
    MAX_REORG_DEPTH,
};
pub use nostrblue_protocol::bch_tips::{
    bch_dust_floor_for_script_len, BCH_DUST_FLOOR_SATS, BCH_P2SH20_DUST_FLOOR_SATS,
    BCH_P2SH32_DUST_FLOOR_SATS, BCH_SATS_PER_BCH, DEFAULT_BCH_EXPLORER_URL,
};
pub use schnorr::{sign_bch_schnorr, verify_bch_schnorr, BCH_SCHNORR_RFC6979_ALGO16};
pub use state::{
    verify_payment_to_address, verify_payment_to_address_with_headers,
    verify_payment_to_address_with_vout, BchBalanceSummary, BchFeeEstimate, BchHeaderSyncStatus,
    BchHistoryEntry, BchOutputRecipient, BchPaymentVerification, BchProjectedSnapshot,
    BchSendResult, BchSweepRemainder, BchWalletEngine, BchWalletState, PendingBroadcastBchTx,
    PendingTxStatus, StrandedTipReceipt,
};
pub use traits::{BchClock, BchFulcrumTransport, BchHeaderStorage, BchRpcRequest, BchStorage};
pub use tx::{
    build_and_sign_p2pkh_tx, build_and_sign_p2pkh_tx_with_scheme, compute_txid_hex,
    encode_op_return_script, extract_op_return_data, extract_p2pkh_script_pubkey_from_scriptsig,
    parse_raw_tx, parse_raw_tx_hex, strip_cashtokens_prefix, ParsedRawTx, ParsedTxInput,
    ParsedTxOutput, SignedBchTx, SigningInputSpec, TxOutputSpec, BCH_SEQUENCE_FINAL,
    BCH_SEQUENCE_LOCKTIME, BCH_SIGHASH_ALL_FORKID, CASHTOKENS_PREFIX_BYTE,
    MAX_OP_RETURN_DATA_BYTES, MAX_OP_RETURN_SCRIPT_BYTES, MAX_STANDARD_BCH_TX_BYTES,
    MIN_BCH_TX_BYTES,
};
pub use u256::U256;
