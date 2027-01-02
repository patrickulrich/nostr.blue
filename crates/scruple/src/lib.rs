//! `nostrblue-scruple` — Cross-platform pure-Rust Scruple (`XSL` / `℈`) wallet engine.
//!
//! Combines:
//! - **SIP-0002 Post-Quantum Federated eCash** (`ecash`): multi-federation management,
//!   ML-DSA-65 `3M > 2N` quorum verification, 1,024-leaf privacy Merkle subtrees,
//!   write-ahead crash-safe swaps/mints/melts, P2PK locks (SQIsign Round-3 Level 1),
//!   mandatory swap-on-receipt, padded privacy `/v1/restore` & `/v1/checkstate`,
//!   and offline `scashA...` token decoding/context-binding verification.
//! - **Scruple L1 On-Chain Wallet** (`onchain`): deterministic `scruple-hd-v1` SQIsign
//!   key derivation (even receive / odd change, gap limit 20), canonical LEB128 tx codec
//!   & signing, Ownership-Proven FSS-RBF (`TxBump`), deterministic coin selection with
//!   UTXO freezing, and batched JSON-RPC 2.0 `scruple-electrum` sync + DSProof monitoring.
//! - **L1 ↔ eCash Bridge** (`bridge`): 1-click on-chain deposit to eCash and eCash melt
//!   withdrawal to a fresh L1 receive address.
//!
//! Zero direct `std::fs`, `std::time`, or HTTP client usage — all I/O flows through
//! [`traits::ScrupleTransport`], [`traits::ScrupleStorage`], [`traits::StarkProverBackend`],
//! and [`traits::ScrupleClock`], ensuring clean portability across Web WASM, Desktop,
//! and FOSS Android.

pub mod bridge;
pub(crate) mod crypto_envelope;
pub mod ecash;
pub mod error;
pub mod onchain;
pub mod traits;
pub mod worker_dispatch;

pub use error::{ScrupleError, ScrupleResult};
pub use scruple_cash_core::{
    compute_nullifier, CompactNote, FederationInfo, FederationStatus, Hash32, LockDescriptor,
    MeltQuote, MeltSpeed, MeltState, MerkleRootResponse, MerkleSubtreeResponse, MintQuote,
    MintQuoteState, Network, NullifierState, P2pkLock, TokenV1, BEARER_LOCK_HASH, DUST_FLOOR,
    GRAINS_PER_SCRUPLE, MAX_SWAP_INPUTS, PK_LEN, SIG_LEN, TREE_DEPTH,
};
pub use traits::{
    HttpResponse, ScrupleClock, ScrupleStorage, ScrupleTransport, StarkInputWitnessDto,
    StarkOutputWitnessDto, StarkProveRequest, StarkProverBackend, TransportError,
};

#[cfg(feature = "native-prover")]
pub use traits::NativeStarkProver;

/// Default Scruple mainnet federation gateway URL ("The Nostr Mint").
pub const DEFAULT_FEDERATION_URL: &str = "https://scruple.grownostr.org";
/// Display name for the default Scruple mainnet federation.
pub const DEFAULT_FEDERATION_NAME: &str = "The Nostr Mint";
/// Default Scruple mainnet Electrum HTTP JSON-RPC URL.
pub const DEFAULT_ELECTRUM_URL: &str = "https://electrum.scruple.money";
/// Default Scruple mainnet Block Explorer base URL.
pub const DEFAULT_EXPLORER_URL: &str = "https://explorer.scruple.money";
/// Mainnet coinbase maturity in blocks.
pub const MAINNET_COINBASE_MATURITY: u64 = 24;
/// Deterministic SQIsign HD account for SIP-0002 user P2PK / Nostr tip lock keys.
pub const USER_LOCK_SQISIGN_ACCOUNT: u32 = 2;
/// Minimum Scruple L1 UTXO / recipient dust floor in grains (`0.00005 XSL`).
pub const L1_DUST_FLOOR_GRAINS: u64 = 5_000;
/// Minimum L1 relay fee rate in grains per byte.
pub const MIN_RELAY_FEE_PER_BYTE: u64 = 1;
