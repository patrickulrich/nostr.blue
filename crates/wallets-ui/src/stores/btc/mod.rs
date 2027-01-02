//! Reactive Dual On-Chain Bitcoin (BTC L1) wallet store:
//! - Default: Unified Funding Key BIP-84 Native SegWit v0 (`bc1q…`)
//! - Switchable: NIP-BC Nostr-Key BIP-341 Taproot (`bc1p…`)
//! - Supports BIP-352 Silent Payments sending, BIP-321 URIs, zero-trust BIP-174 PSBTs
//!   (LocalKey, External NIP-55, WatchOnly export/import), 1-click NIP-BC -> Funding Key
//!   sweeps, UTXO coin control, and opt-in BIP-125 RBF fee bumping.

pub mod init;
#[cfg(feature = "btc_native")]
pub mod native;
pub mod signals;
pub mod worker;

pub use init::{
    accept_btc_onchain_terms, active_mode_peek, allocate_next_funding_address,
    build_unsigned_psbt, can_rbf_tx, execute_rbf_bump, execute_send_for_port,
    execute_sweep_nipbc_to_funding, fetch_live_fee_tiers, has_accepted_terms,
    import_and_broadcast_signed_psbt, init_and_sync_wallet, init_wallet_engine,
    is_valid_mainnet_silent_payment_address, is_wallet_ready, parse_btc_onchain_send_input,
    preview_rbf_bump, preview_send, preview_send_for_port, preview_sweep_nipbc_to_funding,
    psbt_base64_to_hex, publish_btc_address_to_nipa3, purge_account_blobs,
    release_ambiguous_spend_lock, reset_btc_wallet_memory, scan_archived_legacy_btc_mnemonics,
    set_active_mode, set_utxo_frozen, set_utxo_label, sign_and_broadcast_preview,
    sweep_archived_legacy_btc_mnemonics, sync_wallet, terms_accepted_reactive,
    verify_fee_within_approved_preview, BtcBroadcastSummary, ParsedBtcOnchainTarget,
};
pub use signals::{
    BtcOnChainStoreState, BtcOnChainStoreStateStoreExt, BtcTxView, BtcUtxoView,
    BTC_ONCHAIN_WALLET, CAP_EXTERNAL_NIP55, CAP_LOCAL_KEY, CAP_WATCH_ONLY,
};
pub use worker::{
    WireBtcWorkerRequest, WireBtcWorkerResponse, WireLegacyMnemonicSweepResult, WirePlannedOutput,
    WireSendPlanPreview, WireWalletMode,
};
