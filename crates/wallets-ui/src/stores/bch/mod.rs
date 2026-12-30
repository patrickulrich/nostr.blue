//! Reactive Bitcoin Cash (`/bchwallet`) self-custodial BIP-44 wallet store,
//! Fulcrum Electrum Cash WSS multiplexer, 3-layer CashAddr discovery & interop
//! publishing, and trust-minimized on-chain BCH tip verifier.

pub mod engine_client;
#[cfg(feature = "bch_native")]
pub mod fulcrum_ws;
pub mod init;
pub mod monitors;
pub mod operation_gate;
pub mod signals;
pub mod storage;
pub mod tips;
pub mod verifier;

pub use init::{
    accept_terms, all_own_receive_addresses, allocate_receive_address, apply_bch_prefs,
    apply_bch_terms, check_terms_accepted, clear_error_banner, clear_stranded_receipt,
    consolidate_utxos, dismiss_archived_legacy_bch_mnemonics, dismiss_legacy_nostr_tip_wallet,
    estimate_send_fee, estimate_send_max_fee, full_rescan_wallet, init_wallet, is_wallet_ready,
    rebroadcast_pending_bch_tx, release_ambiguous_bch_tx, reset_header_cache,
    rotate_and_publish_tip_address, send_bch, send_bch_max, set_custom_server_url, set_tx_memo,
    set_utxo_frozen, set_utxo_label, sweep_archived_legacy_bch_mnemonics, sweep_external_mnemonic,
    sweep_legacy_nostr_tip_wallet, sweep_wif, sync_headers_now, sync_wallet, update_bch_prefs,
    LegacyTipWalletSweepOutcome,
};
#[cfg(feature = "marketplace")]
pub use init::verify_bch_payment;
pub use signals::{
    get_recipient_info_tracked, peek_recipient_info, reset_bch_signals, trim_address_cache,
    BchDisplayUnit, BchPrefsData, BchRecipientInfo, BchTransportMode, BchWalletStatus,
    BchWalletStoreStoreExt, BCH_WALLET,
};
pub use storage::purge_account_blobs;
pub use tips::{
    clear_tip_session_caches, fetch_recipient_bch_info, invalidate_recipient_bch_cache,
    publish_my_bch_address, queue_bch_address_request, retry_stranded_tip_receipt, send_bch_tip,
    SendBchTipRequest,
};
pub use verifier::{
    enqueue_bch_tip_verification, get_verified_bch_tip, park_tip_events_awaiting_address,
    VERIFIED_BCH_TIPS_VERSION,
};

/// Reset all in-memory Bitcoin Cash wallet state, Fulcrum WSS, monitors, and caches (logout / lock).
pub fn reset_bch_state() {
    init::shutdown_runtime();
    clear_tip_session_caches();
    verifier::clear_verifier_caches();
    reset_bch_signals();
}
