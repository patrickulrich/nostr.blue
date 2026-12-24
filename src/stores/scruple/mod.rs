//! Reactive Scruple (`XSL` / `℈`) dual-layer wallet store:
//! - SIP-0002 Post-Quantum Federated eCash (`scashA...`, Winterfell STARKs, ML-DSA-65 BFT)
//! - Scruple L1 On-Chain HD Wallet (`scruple-hd-v1`, SQIsign, `scruple-electrum`, FSS-RBF)
//! - 1-click L1 ↔ eCash Bridge
//! - Nostr Scruple Tips (`kind:10022` & `kind:9322`)

pub mod init;
pub mod monitors;
pub mod operation_gate;
pub mod prover;
pub mod signals;
pub mod storage;
pub mod tips;
pub mod transport;

pub use init::{
    accept_terms, allocate_receive_address, apply_scruple_prefs, apply_scruple_terms,
    bridge_deposit_l1_to_ecash, bridge_withdraw_ecash_to_l1, bump_l1_tx_fee, check_terms_accepted,
    clear_engines, clear_error_banners, estimate_l1_fee, init_wallet, is_wallet_ready,
    join_federation, migrate_retired_ecash_notes, receive_ecash_token, remove_federation,
    request_mint_quote, restore_ecash_federation, send_ecash_bearer, send_ecash_p2pk, send_l1,
    send_l1_max, set_electrum_url, set_federation_cors_proxy, set_utxo_frozen, sync_all,
    update_scruple_prefs,
};
#[cfg(feature = "marketplace")]
pub use init::verify_l1_payment;
pub use monitors::stop_background_monitors;
pub use signals::{
    is_tip_commitment_verified, peek_tip_config,
    reset_scruple_signals, trim_tip_config_cache, PendingTipStatus, ScruplePrefsData,
    ScrupleWalletStatus, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET,
};
pub use storage::purge_account_blobs;
pub use tips::{
    clear_tip_session_caches, fetch_and_claim_incoming_tips, fetch_tip_config,
    publish_my_tip_config, send_scruple_tip, SendScrupleTipRequest,
};

/// Reset all in-memory Scruple wallet state, engines, monitors, and tip caches (logout / lock).
pub fn reset_scruple_state() {
    stop_background_monitors();
    clear_engines();
    clear_tip_session_caches();
    reset_scruple_signals();
}
