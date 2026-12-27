//! Cashu NIP-60 wallet implementation
//!
//! This module implements a Cashu ecash wallet with NIP-60 Nostr integration.
//! It provides:
//! - Multi-mint wallet management via CDK
//! - NIP-60 token/history event publishing
//! - Lightning integration (mint/melt quotes)
//! - P2PK support with DLEQ verification
//! - Offline event queue with retry
//! - Dual persistence: IndexedDB cache + NIP-60 source of truth
//! - Keyset helpers
//! - Quote lifecycle management
#[cfg(all(test, feature = "cashu_native"))]
mod database_conformance;
/// Browser-only sibling of `database_conformance` — runs the same harness
/// against IndexedDB via `cargo test --target wasm32-unknown-unknown`
/// (browser mode: WASM_BINDGEN_USE_BROWSER=1; see .cargo/config.toml).
#[cfg(all(
    test,
    target_arch = "wasm32",
    feature = "web",
    not(feature = "native")
))]
mod database_conformance_wasm;
pub mod errors;
pub mod events;
pub mod history;
pub mod idb;
pub mod init;
pub mod keyset;
pub mod lightning;
pub mod migration;
pub mod mint_mgmt;
pub mod mint_backup;
pub mod mpp;
pub mod nutzap;
/// NUT-30 on-chain BTC deposit/withdrawal (capability-gated by the UI).
pub mod onchain;
pub mod nutzap_signals;
pub mod offline_receive;
pub mod payment_request;
pub mod proof_recovery;
pub mod proofs;
pub mod receive;
pub mod recovery;
/// Dual-read union of app-level pending tracking and cdk's native
/// transaction ledger (native saga adoption, stage S2).
pub mod recovery_union;
pub mod send;
pub mod signals;
pub mod swap;
pub mod transfer;
pub mod types;
pub mod ws;
#[allow(unused_imports)]
pub use self::ws::{
    poll_proof_states, subscribe_to_proof_states, ProofState as MintProofState,
    ProofStateNotification,
};
#[allow(unused_imports)]
pub use events::enqueue_cashu_event;
pub use init::{accept_terms, check_terms_accepted, create_wallet, init_wallet};
#[allow(unused_imports)]
pub use internal::parse_cashu_p2pk_pubkey;
#[allow(unused_imports)]
pub use lightning::create_history_event_with_type;
#[allow(unused_imports)]
pub use lightning::{
    check_mint_quote_status, create_bolt12_melt_quote, create_melt_quote, create_mint_quote,
    melt_tokens, mint_tokens_from_quote, preview_melt_fees, MeltExecutionOutcome, MeltFeePreview,
};
#[allow(unused_imports)]
pub use mint_mgmt::{
    add_mint, consolidate_all_mints, discover_mints, get_mint_info, get_mint_proof_count,
    get_mint_spendable_balance, get_mint_unit_spendable_balance, get_mints,
    get_total_proof_count, remove_mint,
};
#[allow(unused_imports)]
pub use mint_mgmt::{check_keyset_collision, KeysetCollision};
pub use mpp::{
    calculate_mpp_split, create_mpp_melt_quotes, execute_mpp_melt, get_balances_per_mint,
    mint_supports_mpp, MppQuoteInfo,
};
#[allow(unused_imports)]
pub use nutzap::{
    fetch_nutzap_info, fetch_pending_nutzaps, get_nutzap_p2pk_pubkey, process_nutzap_event,
    publish_nutzap_info, redeem_nutzap, restore_nutzap_state, send_nutzap,
    start_nutzap_subscription, validate_nutzap_recipient, validate_nutzap_recipient_with_info,
    NutzapInfo, NutzapMint, NutzapRedeemResult, NutzapSendResult, NutzapStatus, PendingNutzap,
};
#[allow(unused_imports)]
pub use nutzap_signals::{
    add_pending_nutzap, cache_nutzap_info, clear_nutzap_state, get_cached_nutzap_info,
    pending_nutzap_count, pending_nutzap_value, reload_nutzap_auto_redeem, remove_pending_nutzap,
    set_nutzap_auto_redeem, update_pending_nutzap_status, MY_NUTZAP_INFO, NUTZAP_AUTO_REDEEM,
    NUTZAP_ENABLED, NUTZAP_INFO_CACHE, NUTZAP_SUBSCRIPTION_ACTIVE, PENDING_NUTZAPS,
};
pub use payment_request::{
    cancel_payment_request, create_payment_request, parse_payment_request, pay_payment_request,
    wait_for_nostr_payment, PAYMENT_CANCELLED_MSG,
};
#[allow(unused_imports)]
pub use proof_recovery::{
    detect_stuck_proofs, find_pending_spent_proofs, recover_pending_spent_proofs,
    recover_reserved_proofs, run_full_recovery, ProofRecoveryResult,
};
#[allow(unused_imports)]
pub use proofs::cdk_proof_to_proof_data;
#[allow(unused_imports)]
pub use receive::{
    parse_token_summary_offline, preview_token, receive_tokens, receive_tokens_with_options,
    P2PKLockInfo, ReceiveTokensOptions, TokenPreview,
};
#[allow(unused_imports)]
pub use recovery::{
    check_cdk_orphan_proofs, cleanup_spent_proofs, mint_all_pending_quotes, recover_cdk_sagas,
    recover_from_seed, refresh_wallet, start_seed_recovery_background, CdkSagaRecoveryResult,
    RecoverySummary,
};
pub use send::{estimate_send_fee, get_wallet_pubkey, send_tokens, send_tokens_p2pk};
pub use send::{extract_y_values_from_token, watch_sent_token_claims};
pub use signals::*;
#[allow(unused_imports)]
pub use swap::{swap_refresh, SwapOptions, SwapResult};
pub use transfer::{estimate_transfer_fees, transfer_between_mints};
pub use types::*;
pub(crate) mod internal;
mod utils;
pub use utils::{mint_matches, normalize_mint_url};
