//! Mostro P2P exchange integration.
//!
//! See `keys.rs` for key management. See `client.rs` for GiftWrap transport.
//! See `flow.rs` for the protocol state-machine message builders.
//! See `node_config.rs` for daemon selection. See `trade_store.rs` for
//! local trade persistence. See `source_tag.rs` for parsing the kind
//! 38383 `source` tag. See `nip78.rs` for terms-of-service NIP-78
//! publication + check. See `restore.rs` for session restore pipeline.

use dioxus::prelude::*;

pub static TRADE_UNREAD: GlobalSignal<usize> = Signal::global(|| 0);

/// Order ID currently open in `MostroTradeDetail` (prevents background
/// session listeners from incrementing `TRADE_UNREAD` or firing redundant
/// notifications for the trade the user is actively viewing).
pub static ACTIVE_TRADE_VIEW_ID: GlobalSignal<Option<String>> = Signal::global(|| None);

/// Specific `(order_id, channel)` (`chat_read_state::PEER` or `DISPUTE`)
/// currently visible to the user in `MostroTradeDetail` (`M8`). Ensures
/// viewing Peer chat never suppresses Solver dispute chat unreads (or vice versa).
pub static ACTIVE_TRADE_CHAT_CHANNEL: GlobalSignal<Option<(String, &'static str)>> =
    Signal::global(|| None);

/// Phase 2.3 (M4/M8): toast queue populated by the background trade
/// monitor when a Mostro action arrives while no trade-detail page is
/// mounted (or while the page is mounted but the user is not actively
/// viewing it).
///
/// Each entry is `(title, body)`. A root-level component
/// (see `mostro_toast_drainer.rs`) drains this queue and renders the
/// toasts via `consume_toast`. Without this queue, daemon refusals
/// (`Action::CantDo`) and bond slash notifications (`Action::BondSlashed`)
/// arriving in the background were silently dropped.
pub static MOSTRO_BACKGROUND_TOASTS: GlobalSignal<Vec<(String, String)>> =
    Signal::global(Vec::new);

/// Number of currently mounted Mostro modal/sheet overlays registered with
/// Android/mobile hardware back navigation (`back_navigation.rs`).
pub static MOSTRO_OVERLAY_OPEN_COUNT: GlobalSignal<usize> = Signal::global(|| 0);

/// Monotonic counter bumped by `back_navigation::close_topmost_mobile_overlay()`
/// when the user presses hardware Back while a Mostro overlay is open.
pub static MOSTRO_OVERLAY_DISMISS_NONCE: GlobalSignal<u64> = Signal::global(|| 0);

/// Dismiss any open Mostro modal/sheet overlay on mobile hardware back.
#[cfg_attr(not(feature = "mobile_platform"), allow(dead_code))]
pub fn dismiss_topmost_mostro_overlay() -> bool {
    if *MOSTRO_OVERLAY_OPEN_COUNT.peek() > 0 {
        let next = MOSTRO_OVERLAY_DISMISS_NONCE.peek().wrapping_add(1);
        *MOSTRO_OVERLAY_DISMISS_NONCE.write() = next;
        return true;
    }
    false
}

/// Phase 2.3: enqueue a toast to be drained by the root-level drainer.
pub fn enqueue_background_toast(title: String, body: String) {
    MOSTRO_BACKGROUND_TOASTS.write().push((title, body));
}

/// Phase 2.3: drain all pending background toasts. Called by the root
/// component on every render; returns the toasts to display.
pub fn drain_background_toasts() -> Vec<(String, String)> {
    let mut queue = MOSTRO_BACKGROUND_TOASTS.write();
    let drained = queue.clone();
    queue.clear();
    drained
}

pub mod admin_keys;
pub mod cashu_escrow;
pub use nostrblue_mostro::chat;
pub mod chat_log;
pub mod chat_read_state;
pub mod client;
pub mod cleanup;
pub mod communities;
pub mod creation_ledger;
pub mod dedup;
pub mod deeplink;
pub mod discovery;
pub mod dispute_store;
pub use nostrblue_mostro::encrypted_attachment;
pub mod flow;
pub mod health_store;
pub use nostrblue_mostro::helpers;
pub mod i18n;
pub mod keys;
pub mod nip78;
pub mod node_config;
pub mod notification_store;
pub mod notifications;
pub mod pending_retry;
pub mod ratings;
pub mod reconciliation;
pub mod reputation_portability;
pub mod restore;
pub mod solver_dms;
pub use nostrblue_mostro::source_tag;
pub mod take;
pub mod toast;
pub mod trade_actions;
pub mod trade_store;
pub mod waiter;

#[allow(unused_imports)]
pub use toast::{emit_toasts, MostroToast, MostroToastKind};

#[allow(unused_imports)]
pub use chat::{chat_filter_legacy, chat_filter_new, decode_chat_event, encode_chat_event};
#[allow(unused_imports)]
pub use dedup::{is_seen, mark_seen};
#[allow(unused_imports)]
pub use helpers::{cant_do_message, parse_node_pubkey};
#[allow(unused_imports)]
pub use admin_keys::{clear as clear_admin_keys, try_get as try_get_admin_keys, AdminKeys, ADMIN_KEYS};
#[allow(unused_imports)]
pub use dispute_store::{clear_all as clear_disputes, filter_for_daemon as disputes_for_daemon, find_by_id as find_dispute, parse_dispute_event, upsert as upsert_dispute, Dispute, DisputeInitiator, DisputeStatus, DISPUTE_EVENT_KIND, DISPUTES};
#[allow(unused_imports)]
pub use waiter::{prune_waiter, prune_waiters_for_order, register_waiter, try_satisfy_waiter};

#[allow(unused_imports)]
pub use communities::{default_node_config, find_by_pubkey, MostroCommunity, COMMUNITIES};

#[allow(unused_imports)]
pub use discovery::{
    discover_daemons, switch_active_daemon, switch_to_daemon_with_force,
    DiscoveredDaemon,
};

#[allow(unused_imports)]
pub use client::{
    active_trade_filter, backfill_active_trades,
    ensure_node_relays_connected, fetch_and_apply_daemon_info, is_creation_or_take_reject_reason,
    resolve_effective_pow, resolve_effective_pow_for_action,
    resolve_effective_pow_for_action_from_sender, send_mostro_message,
    start_background_trade_monitor, unwrap_mostro_response, validate_pow_ceiling,
};
#[allow(unused_imports)]
pub use flow::{
    accept_cancel, add_bond_invoice, add_invoice, admin_add_solver, cancel, dispute, fiat_sent,
    last_trade_index, new_order, rate_user, release, request_orders, restore_session,
    take_buy, take_sell, SolverPermission,
};
#[allow(unused_imports)]
pub use keys::{
    export_mnemonic, import_mnemonic, init, reset, set_privacy_mode, try_get,
    MostroKeyState, MostroKeys, MOSTRO_KEYS,
    MOSTRO_PRIVACY_MODE,
};
#[allow(unused_imports)]
pub use nip78::{
    accept_p2p_terms, check_p2p_terms_accepted, reset as reset_terms, P2P_TERMS_ACCEPTED,
    P2P_TERMS_D_TAG, P2P_TERMS_VERSION, P2P_TERMS_VERSION_ACCEPTED,
};
#[allow(unused_imports)]
pub use notification_store::{
    init_from_cache as init_notifications_from_cache,
    mark_read as mark_notification_read,
    push as push_notification, refresh_from_relays as refresh_notifications,
    MostroNotification, NOTIFICATIONS, NOTIFICATIONS_D_TAG,
};
#[allow(unused_imports)]
pub use node_config::{
    clear_config as clear_node_config, init_from_cache as init_node_config_from_cache,
    save_config as save_node_config,
    sync_relays_from_nip65, try_get as try_get_node_config, update_pow_from_event,
    update_relays_from_nip65_event, validate_against_node_limits,
    MostroNodeConfig, MostroNodeInfo, ResolvedDaemon, KNOWN_DAEMONS, MOSTRO_NODE_CONFIG,
    MOSTRO_NODE_INFO, NODE_CONFIG_D_TAG, NODE_CONFIG_VERSION,
    resolve_daemon_for_trade, monitored_daemon_relays,
};
#[allow(unused_imports)]
pub use restore::{
    fetch_own_user_info, handle_restore_event, init_from_cache as init_restore_from_cache,
    is_restore_in_progress, merge_small_orders, recover_order_by_id, request_last_trade_index,
    request_restore, RestoreStage, RestoreState, OWN_REPUTATION, RESTORE_STATE,
};
#[allow(unused_imports)]
pub use source_tag::{parse_source_tag, ParsedSourceTag};
#[allow(unused_imports)]
pub use take::{check_source_tag_daemon_switch, take_order, TakeRequest, TakeResult};
#[allow(unused_imports)]
pub use reconciliation::reconcile_order_event;
#[allow(unused_imports)]
pub use cleanup::run_all_cleanup_loops;
#[allow(unused_imports)]
pub use ratings::{
    clear_ratings, parse_rating_event,
    rating_filter, record_peer_reputation, upsert_rating,
    RATINGS, RATING_EVENT_KIND,
};
#[allow(unused_imports)]
pub use trade_store::{
    active_trades, active_trades_for_daemon, all_trades_for_daemon, apply_status,
    apply_status_for_action, apply_status_with_recovery, find_by_order_id,
    init_from_cache as init_trades_from_cache, insert_range_child_placeholder,
    is_status_transition_allowed, publish as publish_trades, remove as remove_trade,
    upsert as upsert_trade, Trade, TradeRole, TradeStatus, TRADES,
};

/// The in-memory half of the Mostro reset: pure signal & RAM writes and nothing
/// else (zero disk or network I/O).
///
/// `stores::account_reset` calls it from `reset_account_signals()`, which runs
/// on BOTH logout AND Web Vault lock (`reset_in_memory_account_state`) AND is
/// verified by the account-reset contract test — so every Mostro signal cleared
/// here is automatically wiped on Vault lock too.
pub fn reset_mostro_memory() {
    keys::clear_memory();
    creation_ledger::reset();
    *TRADE_UNREAD.write() = 0;
    *ACTIVE_TRADE_VIEW_ID.write() = None;
    *ACTIVE_TRADE_CHAT_CHANNEL.write() = None;
    *MOSTRO_BACKGROUND_TOASTS.write() = Vec::new();
    *MOSTRO_OVERLAY_OPEN_COUNT.write() = 0;
    *MOSTRO_OVERLAY_DISMISS_NONCE.write() = 0;
    deeplink::clear_pending_daemon_switch_prompt();
    dispute_store::clear_all();
    ratings::clear_ratings();
    waiter::clear_all();
    dedup::clear();
    client::clear_recent_pre_rotation_keys();
    crate::services::mostro_push::clear_session_state();
    trade_store::clear_memory();
    notification_store::clear_memory();
    node_config::clear_memory();
    nip78::clear_memory();
    restore::clear_memory();
    reputation_portability::clear_memory();
    solver_dms::clear_memory();
    health_store::clear_all();
    pending_retry::clear();
    chat_read_state::clear_memory();
    crate::services::payments::btc_price::clear_mostro_rates();
    crate::stores::social::p2p_store::clear_caches();
    crate::stores::ui::p2p_settings::clear_memory();
}

/// The storage half of the Mostro reset: deletes every `{account_pubkey}`-scoped
/// persistent cache even after `clear_auth()` has nulled `auth_store::get_pubkey()`.
///
/// Synchronous, no async — `stores::account_reset::reset_all_account_state` calls
/// it on logout with the `pubkey` captured before `clear_auth()`.
pub fn reset_mostro_state(account_pubkey: Option<&str>) {
    reset_mostro_storage_inner(account_pubkey, true, false);
}

/// Reset the Mostro local session for the "Reset Mostro Session" settings action.
///
/// Funding-Key-safe: NEVER generates, alters, or deletes the Unified 24-Word
/// Funding Key, and preserves the monotonic per-`(account, identity_pk)`
/// `trade_index` floor so the next trade always steps forward down the index.
pub async fn reset_mostro(publish_node_config: bool) -> Result<(), String> {
    let account_pubkey = crate::stores::auth_store::get_pubkey();
    client::unregister_monitors().await;
    if publish_node_config {
        node_config::clear_config().await?;
    }
    reset_mostro_storage_inner(account_pubkey.as_deref(), !publish_node_config, true);
    reset_mostro_memory();
    // Re-initialize from the preserved Unified Funding Key (if present) without
    // generating any new mnemonic.
    keys::init();
    Ok(())
}

/// Wipe only local identity-bound Mostro session caches (trades, chats, read
/// states, notifications, attestations, solver inbox, backfill cursors, ledger,
/// dedup, restore, ratings, unread counters) while preserving daemon selection
/// (`MOSTRO_NODE_CONFIG`) and UI preferences (`MOSTRO_SETTINGS`). Used by
/// `keys::replace_identity_session` and `keys::switch_identity_epoch_session`.
pub(crate) fn reset_identity_session_caches(account_pubkey: Option<&str>) {
    chat_read_state::reset_all_for_account(account_pubkey);
    chat_log::clear_all_for_account(account_pubkey);
    client::clear_backfill_cursors_for_account(account_pubkey);
    reputation_portability::reset_for_account(account_pubkey);
    solver_dms::reset_for_account(account_pubkey);
    trade_store::clear_all_for_account(account_pubkey);
    notification_store::reset_for_account(account_pubkey);
    creation_ledger::reset();
    dispute_store::clear_all();
    ratings::clear_ratings();
    waiter::clear_all();
    dedup::clear();
    client::clear_recent_pre_rotation_keys();
    pending_retry::clear();
    restore::reset_for_account(account_pubkey);
    if dioxus::core::Runtime::try_current().is_some() {
        *TRADE_UNREAD.write() = 0;
        *ACTIVE_TRADE_VIEW_ID.write() = None;
        *ACTIVE_TRADE_CHAT_CHANNEL.write() = None;
        *MOSTRO_BACKGROUND_TOASTS.write() = Vec::new();
    }
}

fn reset_mostro_storage_inner(
    account_pubkey: Option<&str>,
    reset_node_config: bool,
    reset_session_keys: bool,
) {
    // Clear chat transcripts, read state, and backfill cursors BEFORE
    // `trade_store::clear_all_for_account()` so both indexed and
    // trade-referenced storage keys are wiped cleanly.
    chat_read_state::reset_all_for_account(account_pubkey);
    chat_log::clear_all_for_account(account_pubkey);
    client::clear_backfill_cursors_for_account(account_pubkey);
    reputation_portability::reset_for_account(account_pubkey);
    solver_dms::reset_for_account(account_pubkey);
    admin_keys::clear_for_account(account_pubkey);
    crate::stores::ui::p2p_settings::reset_for_account(account_pubkey);
    if reset_session_keys {
        keys::reset_session();
    } else {
        keys::clear_memory();
    }
    if reset_node_config {
        node_config::reset_for_account(account_pubkey);
    }
    trade_store::clear_all_for_account(account_pubkey);
    crate::services::mostro_push::clear_for_account(account_pubkey);
    nip78::reset_for_account(account_pubkey);
    notification_store::reset_for_account(account_pubkey);
    restore::reset_for_account(account_pubkey);
    if reset_node_config {
        nostrblue_core::lifecycle::mostro_storage_keys::sweep_mostro_storage_for_account(
            account_pubkey,
        );
    }
}


