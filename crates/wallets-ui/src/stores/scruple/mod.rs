//! Reactive Scruple (`XSL` / `℈`) dual-layer wallet store:
//! - SIP-0002 Post-Quantum Federated eCash (`scashA...`, Winterfell STARKs, ML-DSA-65 BFT)
//! - Scruple L1 On-Chain HD Wallet (`scruple-hd-v1`, SQIsign, `scruple-electrum`, FSS-RBF)
//! - 1-click L1 ↔ eCash Bridge
//! - Nostr Scruple Tips (`kind:10022` & `kind:9322`)

pub mod electrum_ws;
pub mod engine_client;
pub mod init;
pub mod monitors;
pub mod operation_gate;
pub mod pending_monitor;
pub mod prover;
pub mod scruplepay;
pub mod signals;
pub mod storage;
pub mod tips;
pub mod transport;
pub mod verifier;

pub use init::{
    abandon_orphaned_deposit, accept_terms, allocate_next_sub_seed_compartment,
    allocate_receive_address, apply_scruple_prefs, apply_scruple_terms, bridge_deposit_l1_to_ecash,
    bridge_withdraw_ecash_to_l1, broadcast_multisig_partial_tx, bump_l1_tx_fee,
    check_terms_accepted, claim_htlc_token, claim_mint_quote_now, clear_all_stale_l1_pending,
    clear_engines, clear_ephemeral_backup_keys, clear_error_banners, clear_restore_report,
    clear_stale_l1_pending, confirm_next_subseed_index, consolidate_ecash_notes,
    create_htlc_invoice, create_htlc_note, create_multisig_vault, create_pairing_invite_qr,
    decode_partial_tx_qr, delete_htlc_invoice, derive_sub_seed_compartment, dismiss_outgoing_token,
    dismiss_unpaid_mint_quote, encode_partial_tx_qr, estimate_l1_fee_with_control,
    export_active_sub_seed_token, export_cosigner_key_share_qr, export_final_vault_qr,
    export_multisig_vault_backup, full_wallet_restore, generate_ephemeral_backup_key,
    get_federation_reserves, get_outgoing_token_secret, has_root_24word_key,
    import_final_vault_qr, import_multisig_vault_backup, import_sub_seed_compartment, init_wallet,
    init_wallet_for_compartment, inspect_multisig_partial_tx, is_wallet_ready, join_federation,
    join_federation_pinned, merge_multisig_partial_txs, migrate_retired_ecash_notes,
    pay_mint_quote_from_l1, poll_mint_quote_now, preview_final_vault_qr,
    propose_multisig_partial_tx, receive_ecash_token, reclaim_expired_p2pk_token,
    reclaim_outgoing_token,
    refresh_multisig_vault_balance, refund_htlc_token, remove_federation,
    remove_imported_compartment, remove_multisig_vault, rename_compartment, request_mint_quote,
    respond_to_pairing_invite_qr, restore_ecash_federation, rotate_tip_lock_key, send_ecash_bearer,
    send_ecash_bearer_typed, send_ecash_p2pk_typed, send_l1_batch, send_l1_max_fitting,
    send_l1_with_coin_control, send_l1_with_options, send_l1_with_options_typed,
    set_default_cors_proxy, set_derived_compartment_archived, set_electrum_url,
    set_federation_cors_proxy, set_l1_address_label, set_soft_balance_cap, set_utxo_frozen,
    set_utxo_label, sign_multisig_partial_tx, switch_compartment, sync_all,
    test_and_save_default_cors_proxy, update_scruple_prefs, verify_cosigner_qr,
    CreatedFinalVaultResult,
};
#[cfg(feature = "marketplace")]
pub use init::{
    extract_token_nullifiers_offline, receive_ecash_token_for_settlement,
    verify_l1_payment_detailed_with_constraints, verify_l1_payment_with_constraints,
};
pub use monitors::stop_background_monitors;
pub use signals::{
    is_tip_commitment_claimed, is_tip_commitment_verified, peek_tip_config, reset_scruple_signals,
    trim_tip_config_cache, ElectrumTransportMode, PendingTipStatus, ScrupleDisplayUnit,
    ScruplePrefsData, ScrupleWalletStatus, ScrupleWalletStoreStoreExt, SCRUPLE_WALLET,
};
pub use storage::purge_account_blobs;
pub use tips::{
    claim_pending_tip, clear_tip_session_caches, dismiss_unsent_tip, fetch_and_claim_incoming_tips,
    fetch_tip_config, get_own_nipa3_scruple_address_tracked, get_unsent_tip_token,
    publish_my_l1_payto_address, publish_my_scruple_profile, publish_my_tip_config,
    queue_tip_config_request, reclaim_unsent_tip_refund, refresh_own_scruple_profile_status,
    retry_publish_unsent_tip, send_scruple_tip, ClaimPendingTipResult, ScrupleProfilePublishResult,
    SendScrupleTipRequest,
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
