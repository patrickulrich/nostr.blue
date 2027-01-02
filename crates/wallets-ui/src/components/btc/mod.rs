//! Dual On-Chain Bitcoin (BTC L1) wallet UI components:
//! - Default: Unified Funding Key BIP-84 Native SegWit v0 (`bc1q…`)
//! - Switchable: NIP-BC Nostr-Key BIP-341 Taproot (`bc1p…`)

pub mod workspace;

pub use workspace::{BtcOnChainPrefillAction, BtcOnChainWorkspace};
