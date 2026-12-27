//! Reactive Spark Bitcoin L2 + Lightning + Hosted Lightning Address (`/sparkwallet`)
//! wallet store, encrypted persistence bridge, live SDK monitors, and NIP-78 backup.

pub mod engine_client;
pub mod init;
pub mod monitors;
pub mod nip78_backup;
pub mod operation_gate;
pub mod signals;
pub mod storage;

#[cfg(not(target_arch = "wasm32"))]
pub use init::reapply_proxy;
pub use init::{
    accept_terms, apply_spark_prefs, apply_spark_terms, check_lightning_address_available,
    check_terms_accepted, claim_deposit, claim_lnurl_withdraw, clear_api_key_override,
    clear_error_banner, clear_standalone_mnemonic, create_bolt11_invoice, create_spark_invoice,
    delete_lightning_address, disconnect_wallet, execute_quoted_withdraw, execute_send,
    export_unilateral_exit_state, get_bitcoin_deposit_address, has_active_spark_key,
    has_api_key_override, has_effective_api_key, import_standalone_mnemonic, init_wallet,
    is_wallet_ready, migrate_standalone_to_unified, optimize_leaves, parse_input,
    pay_bolt11_verified, preview_send, publish_lightning_address_to_nostr, publish_nip78_backup,
    quote_full_drain_withdraw, refund_deposit, register_lightning_address,
    restore_from_nip78_backup, set_api_key_override, set_private_mode,
    sweep_legacy_spark_mnemonic, switch_key_source, sync_wallet, update_spark_prefs,
};
pub use monitors::{start_receive_poll, stop_receive_poll};
pub use signals::{
    reset_spark_signals, SparkKeySource, SparkPrefsData, SparkWalletStatus,
    SparkWalletStoreStoreExt, SPARK_WALLET,
};
pub use storage::purge_account_blobs;

/// Reset all in-memory Spark wallet state, SDK background tasks, monitors, and signals
/// (called on logout, account switch, or Web Vault lock).
pub fn reset_spark_state() {
    init::shutdown_runtime();
    reset_spark_signals();
}
