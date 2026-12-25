//! Reactive Scruple (`XSL` / `℈`) dual-layer wallet store:
//! - SIP-0002 Post-Quantum Federated eCash (`scashA...`, Winterfell STARKs, ML-DSA-65 BFT)
//! - Scruple L1 On-Chain HD Wallet (`scruple-hd-v1`, SQIsign, `scruple-electrum`, FSS-RBF)
//! - 1-click L1 ↔ eCash Bridge
//! - Nostr Scruple Tips (`kind:10022` & `kind:9322`)

pub mod electrum_ws;
pub mod init;
pub mod monitors;
pub mod operation_gate;
pub mod pending_monitor;
pub mod prover;
pub mod signals;
pub mod storage;
pub mod tips;
pub mod transport;
pub mod verifier;

pub use init::{
    abandon_orphaned_deposit, accept_terms, allocate_receive_address, apply_scruple_prefs,
    apply_scruple_terms, bridge_deposit_l1_to_ecash, bridge_withdraw_ecash_to_l1, bump_l1_tx_fee,
    check_terms_accepted, claim_mint_quote_now, clear_engines, clear_error_banners,
    clear_restore_report, clear_stale_l1_pending, consolidate_ecash_notes,
    dismiss_unpaid_mint_quote, estimate_l1_fee, full_wallet_restore, get_federation_reserves,
    get_outgoing_token_secret, init_wallet, is_wallet_ready, join_federation,
    migrate_retired_ecash_notes, pay_mint_quote_from_l1, poll_mint_quote_now,
    receive_ecash_token, reclaim_outgoing_token, remove_federation, request_mint_quote,
    restore_ecash_federation, rotate_tip_lock_key, send_ecash_bearer, send_ecash_p2pk,
    send_l1_batch, send_l1_max, send_l1_with_options, set_electrum_url, set_federation_cors_proxy,
    set_soft_balance_cap, set_utxo_frozen, set_utxo_label, sync_all, update_scruple_prefs,
};
#[cfg(feature = "marketplace")]
pub use init::{verify_l1_payment, verify_l1_payment_detailed};
pub use monitors::stop_background_monitors;
pub use signals::{
    is_tip_commitment_verified, peek_tip_config, reset_scruple_signals, trim_tip_config_cache,
    ElectrumTransportMode, PendingTipStatus, ScrupleDisplayUnit, ScruplePrefsData,
    ScrupleWalletStatus, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET,
};
pub use storage::purge_account_blobs;
pub use tips::{
    clear_tip_session_caches, dismiss_unsent_tip, fetch_and_claim_incoming_tips, fetch_tip_config,
    get_unsent_tip_token, publish_my_tip_config, queue_tip_config_request,
    reclaim_unsent_tip_refund, retry_publish_unsent_tip, send_scruple_tip, SendScrupleTipRequest,
};
pub use verifier::{enqueue_mode2_tip_verification, VERIFIED_TIP_COMMITMENTS_VERSION};

/// Reset all in-memory Scruple wallet state, engines, monitors, WS push, and tip caches (logout / lock).
pub fn reset_scruple_state() {
    stop_background_monitors();
    electrum_ws::stop_electrum_ws();
    clear_engines();
    clear_tip_session_caches();
    verifier::clear_observer_verifier_caches();
    reset_scruple_signals();
}
