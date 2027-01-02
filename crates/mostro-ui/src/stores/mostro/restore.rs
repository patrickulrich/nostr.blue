//! Mostro session restore pipeline
//!
//! When the app starts (or the user re-authenticates), this module:
//!
//! 1. Sends a `RestoreSession` request to the configured Mostro daemon
//!    using the **identity key** as both seal signer and rumor author.
//! 2. Listens for GiftWraps addressed to the identity key.
//! 3. Parses `RestoreData(RestoreSessionInfo)` responses (bypassing
//!    `verify()` which fails on restore payloads).
//! 4. Re-derives trade keys for each restored order and upserts them
//!    into the trade store.
//! 5. Handles `LastTradeIndex` to sync the local monotonic counter.
//!
//! The daemon's `restore_session.rs` sends the response back to the
//! rumor-author pubkey (which is the identity key for restore requests).

use crate::stores::subscription_manager::{ReqWatcher, SubTarget, WatchEnd};
use dioxus::prelude::*;

use mostro_core::prelude::*;
use nostr::nips::nip44;
use nostr::prelude::*;
use serde::{Deserialize, Serialize};
use std::result::Result;
use std::sync::atomic::{AtomicU64, Ordering};

/// Monotonic generation bumped on every new restore start, reset, or daemon
/// switch so abandoned restore tasks immediately abort and never write stale
/// daemon data under a newly selected daemon (`C10`).
static RESTORE_GENERATION: AtomicU64 = AtomicU64::new(1);

fn bump_restore_generation() -> u64 {
    RESTORE_GENERATION.fetch_add(1, Ordering::SeqCst).wrapping_add(1)
}

#[derive(Clone)]
struct RestoreTarget {
    daemon_pubkey_hex: String,
    daemon_pk: PublicKey,
    daemon_relays: Vec<String>,
    relay_urls: Vec<nostr::types::RelayUrl>,
    session_gen: u64,
    restore_gen: u64,
}

fn is_restore_current(target: &RestoreTarget) -> bool {
    if !crate::stores::auth_store::session_current(target.session_gen) {
        return false;
    }
    if RESTORE_GENERATION.load(Ordering::SeqCst) != target.restore_gen {
        return false;
    }
    node_config::try_get()
        .is_some_and(|c| c.pubkey.eq_ignore_ascii_case(&target.daemon_pubkey_hex))
}

use super::client::{
    resolve_effective_pow, send_mostro_message, unwrap_mostro_response_from,
    validate_correlated_rpc_reply,
};
use super::flow;
use super::keys;
use super::node_config;
use super::trade_store::{self, Trade, TradeRole, TradeStatus};

type MostroAction = mostro_core::prelude::Action;
type MostroPayload = mostro_core::prelude::Payload;

const RESTORE_STATE_KEY: &str = "mostro_restore_state";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RestoreStage {
    Idle,
    SendingRequest,
    WaitingResponse,
    Done,
    Failed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RestoreState {
    pub stage: RestoreStage,
    pub restored_count: usize,
    pub last_error: Option<String>,
    /// Phase 3.2 (M6): Unix-secs timestamp of the last transition into
    /// `WaitingResponse`. Used by the timeout watchdog to detect races
    /// with subsequent retry attempts (the watchdog captures this value
    /// when spawned and only fails the restore if the timestamp still
    /// matches when the timeout fires).
    #[serde(default)]
    pub started_at: i64,
}

impl Default for RestoreState {
    fn default() -> Self {
        Self {
            stage: RestoreStage::Idle,
            restored_count: 0,
            last_error: None,
            started_at: 0,
        }
    }
}

pub static RESTORE_STATE: GlobalSignal<RestoreState> = Signal::global(RestoreState::default);

/// Cached reputation snapshot for our own Mostro identity, fetched via the
/// `mostro-core 0.18.0` `Action::UserInfo` request/reply flow.
pub static OWN_REPUTATION: GlobalSignal<Option<mostro_core::user::UserInfo>> = Signal::global(|| None);

pub fn clear_own_reputation() {
    *OWN_REPUTATION.write() = None;
}

fn active_restore_state_key() -> String {
    let pk = dioxus::core::Runtime::try_current()
        .and_then(|_| crate::stores::auth_store::get_pubkey());
    nostrblue_core::lifecycle::mostro_storage_keys::restore_state_key(pk.as_deref())
}

pub fn init_from_cache() {
    let scoped = active_restore_state_key();
    let raw = match crate::platform::storage::get::<String>(&scoped) {
        Ok(s) => Some(s),
        Err(_) if scoped != RESTORE_STATE_KEY => {
            if let Ok(legacy) = crate::platform::storage::get::<String>(RESTORE_STATE_KEY) {
                let _ = crate::platform::storage::set(&scoped, &legacy);
                let _ = crate::platform::storage::delete(RESTORE_STATE_KEY);
                Some(legacy)
            } else {
                None
            }
        }
        Err(_) => None,
    };
    if let Some(state) = raw
        && let Ok(mut parsed) = serde_json::from_str::<RestoreState>(&state) {
            // A restore that was interrupted mid-flight (SendingRequest /
            // WaitingResponse) when the app was closed can NEVER complete
            // on the next boot: the reply listener is live-only (it does
            // not backfill events published while we were closed), and the
            // 30s timeout watchdog died with the old process. Leaving the
            // stage as in-progress would keep `is_restore_in_progress()`
            // true forever, permanently disabling the Take/Create buttons
            // (take.rs:71, take_mostro_button.rs:31) and breaking the
            // auto-trigger (mod.rs/home.rs break on `!= Idle`). Coerce to
            // Idle so the boot poll re-fires a fresh restore.
            if matches!(
                parsed.stage,
                RestoreStage::SendingRequest | RestoreStage::WaitingResponse
            ) {
                log::warn!(
                    "Mostro restore was interrupted at {:?} — resetting to Idle for re-trigger",
                    parsed.stage
                );
                parsed = RestoreState {
                    stage: RestoreStage::Idle,
                    restored_count: parsed.restored_count,
                    last_error: parsed.last_error.take(),
                    started_at: 0,
                };
                *RESTORE_STATE.write() = parsed;
                persist_state();
            } else {
                *RESTORE_STATE.write() = parsed;
            }
        }
}

/// Clear in-memory restore state and own reputation only (pure memory — safe on
/// Web Vault lock and `account_reset::reset_account_signals`).
pub fn clear_memory() {
    let _ = bump_restore_generation();
    if dioxus::core::Runtime::try_current().is_some() {
        *RESTORE_STATE.write() = RestoreState::default();
        *OWN_REPUTATION.write() = None;
    }
}

pub fn reset_for_account(account_pubkey: Option<&str>) {
    let scoped =
        nostrblue_core::lifecycle::mostro_storage_keys::restore_state_key(account_pubkey);
    let _ = crate::platform::storage::delete(&scoped);
    let _ = crate::platform::storage::delete(RESTORE_STATE_KEY);
    clear_memory();
}

pub fn reset() {
    let pk = dioxus::core::Runtime::try_current()
        .and_then(|_| crate::stores::auth_store::get_pubkey());
    reset_for_account(pk.as_deref());
}

/// E5: True if a restore is currently in flight (sending or waiting for
/// the daemon's reply). Used by `take_order` / `new_order` callers to
/// refuse creating a new trade while the trade-index counter might be
/// advanced by the restore sync. See `take.rs::take_order` for the
/// rationale.
pub fn is_restore_in_progress() -> bool {
    matches!(
        RESTORE_STATE.read().stage,
        RestoreStage::SendingRequest | RestoreStage::WaitingResponse
    )
}

fn persist_state() {
    let json = serde_json::to_string(&*RESTORE_STATE.peek()).unwrap_or_default();
    let _ = crate::platform::storage::set(&active_restore_state_key(), &json);
}

/// Map a daemon-reported status string to our internal `TradeStatus`.
///
/// Phase 2.2 (M1/M2/M3) corrections:
/// - `"in-progress"` now maps to `Active` (was incorrectly `Dispute`).
///   Per `mostro-core/src/order.rs`, `InProgress` is the live-trade state
///   BETWEEN `Active` and `FiatSent`, distinct from `Dispute`. The previous
///   mapping surfaced a false "in dispute" badge for active trades.
/// - `"settled-by-admin"` now maps to `Settled` (was `Success`) to stay
///   consistent with `apply_mostro_action`'s `AdminSettled → Settled`
///   mapping (which intentionally keeps the trade non-terminal so a
///   subsequent `PaymentFailed` can still apply).
/// - `"waiting-maker-bond"` now maps to `WaitingMakerBond` (was collapsed
///   to `WaitingBond`).
/// - Unknown statuses preserve the existing status (was hardcoded to
///   `Pending`, which could regress an active trade if the daemon adds a
///   new status we don't recognize yet).
fn status_from_daemon(s: &str, existing: Option<TradeStatus>) -> TradeStatus {
    match s {
        "pending" => TradeStatus::Pending,
        "waiting-buyer-invoice" => TradeStatus::WaitingBuyerInvoice,
        "waiting-payment" => TradeStatus::WaitingSellerToPay,
        "active" | "in-progress" => TradeStatus::Active,
        "fiat-sent" => TradeStatus::FiatSent,
        "settled-hold-invoice" | "settled-by-admin" => TradeStatus::Settled,
        "success" | "completed-by-admin" => TradeStatus::Success,
        "canceled" => TradeStatus::Canceled,
        "cooperatively-canceled" => TradeStatus::CooperativelyCanceled,
        "canceled-by-admin" => TradeStatus::CanceledByAdmin,
        "expired" => TradeStatus::Expired,
        "dispute" => TradeStatus::Dispute,
        "payment-failed" => TradeStatus::PaymentFailed,
        "waiting-taker-bond" => TradeStatus::WaitingTakerBond,
        "waiting-maker-bond" => TradeStatus::WaitingMakerBond,
        _ => {
            log::warn!("Unknown Mostro status from daemon: {s:?}; preserving existing");
            existing.unwrap_or(TradeStatus::Pending)
        }
    }
}

pub async fn request_restore() -> Result<(), String> {
    request_restore_with_retry(3).await
}

/// Query the configured Mostro daemon for our own identity's reputation
/// snapshot (`Action::UserInfo`, `mostro-core 0.18.0`).
///
/// Uses a fresh ephemeral outer key (`event.sender != event.identity`) with a
/// subscribe-before-send targeted `ReqWatcher` so the long-lived identity key
/// is never exposed on public relays and the daemon's
/// `ReputationIdentityRequired` check passes.
pub async fn fetch_own_user_info() -> Result<mostro_core::user::UserInfo, String> {
    let mostro_keys = keys::try_get().ok_or("Mostro keys not initialized")?;
    let node = node_config::try_get().ok_or("Mostro node not configured")?;
    let daemon_pk = super::helpers::parse_node_pubkey(&node.pubkey)
        .map_err(|e| format!("Invalid daemon pubkey: {e}"))?;
    let Some(client) = crate::stores::nostr_client::get_client() else {
        return Err("Nostr client not ready".to_string());
    };
    let urls: Vec<nostr::types::RelayUrl> = node
        .relays
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .collect();
    if urls.is_empty() {
        return Err("No daemon relays configured".to_string());
    }

    let expected_gen = crate::stores::auth_store::session_generation();
    super::client::ensure_node_relays_connected().await;
    if !crate::stores::auth_store::session_current(expected_gen) {
        return Err("Session changed while fetching user info".to_string());
    }
    let message = flow::user_info();
    let expected_req_id = message.get_inner_message_kind().request_id;
    let pow = resolve_effective_pow(&node, daemon_pk).await;
    if !crate::stores::auth_store::session_current(expected_gen) {
        return Err("Session changed while fetching user info".to_string());
    }

    let ephemeral_keys = Keys::generate();
    let ephemeral_pk = ephemeral_keys.public_key();
    let reply_filter = Filter::new()
        .kind(nostr::event::Kind::PrivateDirectMessage)
        .author(daemon_pk)
        .pubkey(ephemeral_pk)
        .since(super::client::live_since_timestamp());
    let targets: Vec<(nostr::types::RelayUrl, Vec<Filter>)> = urls
        .iter()
        .map(|url| (url.clone(), vec![reply_filter.clone()]))
        .collect();

    let mut reply_watch = ReqWatcher::open(
        client,
        SubTarget::Targeted(targets),
        None,
        "mostro user_info",
    )
    .await?;
    if !crate::stores::auth_store::session_current(expected_gen) {
        reply_watch.close().await;
        return Err("Session changed while fetching user info".to_string());
    }

    if let Err(e) = send_mostro_message(
        &message,
        &mostro_keys.identity_keys,
        &ephemeral_keys,
        daemon_pk,
        &node.relays,
        pow,
    )
    .await
    {
        reply_watch.close().await;
        return Err(e);
    }
    if !crate::stores::auth_store::session_current(expected_gen) {
        reply_watch.close().await;
        return Err("Session changed while fetching user info".to_string());
    }

    let watch_keys = ephemeral_keys.clone();
    let (reply, _end) = reply_watch
        .wait(std::time::Duration::from_secs(15), move |event: nostr::event::Event| {
            let watch_keys = watch_keys.clone();
            async move {
                if event.kind != nostr::event::Kind::PrivateDirectMessage
                    && event.kind != nostr::event::Kind::GiftWrap
                {
                    return None;
                }
                if !event.tags.public_keys().any(|pk| pk == ephemeral_pk) {
                    return None;
                }
                let unwrapped =
                    match unwrap_mostro_response_from(&event, &watch_keys, &daemon_pk).await {
                        Ok(Some(u)) => u,
                        _ => return None,
                    };
                if matches_user_info_rpc_reply(&unwrapped.message, expected_req_id) {
                    Some(unwrapped)
                } else {
                    None
                }
            }
        })
        .await;
    reply_watch.close().await;

    if !crate::stores::auth_store::session_current(expected_gen) {
        return Err("Session changed while fetching user info".to_string());
    }

    let Some(unwrapped) = reply else {
        return Err("Daemon did not reply to user-info request within 15s".to_string());
    };

    let kind = unwrapped.message.get_inner_message_kind();
    match &kind.action {
        MostroAction::UserInfo => {
            let info = match &kind.payload {
                Some(MostroPayload::UserInfo(info)) => info.clone(),
                _ => mostro_core::user::UserInfo::default(),
            };
            let current_daemon_matches = node_config::try_get()
                .is_some_and(|c| c.pubkey.eq_ignore_ascii_case(&node.pubkey));
            if crate::stores::auth_store::session_current(expected_gen)
                && current_daemon_matches
            {
                *OWN_REPUTATION.write() = Some(info.clone());
            }
            Ok(info)
        }
        MostroAction::CantDo => {
            if matches!(
                &kind.payload,
                Some(MostroPayload::CantDo(Some(
                    CantDoReason::ReputationIdentityRequired
                )))
            ) {
                let empty = mostro_core::user::UserInfo::default();
                if crate::stores::auth_store::session_current(expected_gen) {
                    *OWN_REPUTATION.write() = Some(empty.clone());
                }
                Ok(empty)
            } else {
                Err(format!("Daemon refused user-info: {:?}", kind.payload))
            }
        }
        other => Err(format!("Unexpected user-info reply action: {other:?}")),
    }
}

pub async fn request_last_trade_index() -> Result<(), String> {
    let mostro_keys = keys::try_get().ok_or("Mostro keys not initialized")?;
    let node = node_config::try_get().ok_or("Mostro node not configured")?;
    let node_pk = super::helpers::parse_node_pubkey(&node.pubkey)
        .map_err(|e| format!("Invalid node pubkey: {e}"))?;
    let Some(client) = crate::stores::nostr_client::get_client() else {
        return Err("Nostr client not ready".to_string());
    };
    let urls: Vec<nostr::types::RelayUrl> = node
        .relays
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .collect();
    if urls.is_empty() {
        return Err("No daemon relays configured".to_string());
    }

    let expected_gen = crate::stores::auth_store::session_generation();
    super::client::ensure_node_relays_connected().await;
    if !crate::stores::auth_store::session_current(expected_gen) {
        return Ok(());
    }
    let pow = super::client::resolve_effective_pow_for_action(
        &node,
        node_pk,
        &MostroAction::LastTradeIndex,
    )
    .await;
    if !crate::stores::auth_store::session_current(expected_gen) {
        return Ok(());
    }

    let target = RestoreTarget {
        daemon_pubkey_hex: node_pk.to_hex(),
        daemon_pk: node_pk,
        daemon_relays: node.relays.clone(),
        relay_urls: urls,
        session_gen: expected_gen,
        restore_gen: RESTORE_GENERATION.load(Ordering::SeqCst),
    };
    let result =
        fetch_last_trade_index_stage(&client, &target, &mostro_keys.identity_keys, pow).await;
    if !crate::stores::auth_store::session_current(expected_gen) {
        return Ok(());
    }
    match result {
        Ok(Some(remote_idx)) => {
            if let Err(e) = keys::sync_trade_index_locked(remote_idx) {
                log::warn!("Failed to sync trade index from LastTradeIndex: {e}");
            } else {
                super::pending_retry::mark_synced();
            }
            Ok(())
        }
        Ok(None) => {
            // `CantDo(NotFound)` or index 0 = valid `no_history`.
            super::pending_retry::mark_synced();
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// Pure, testable validator for an inbound `Action::LastTradeIndex` or
/// `Action::CantDo` reply correlated by `expected_request_id`.
///
/// Returns:
/// - `Ok(Some(idx))` when `0 < idx <= MAX_TRADE_INDEX`
/// - `Ok(None)` when `idx == 0` or `CantDo(NotFound)` (valid `no_history`)
/// - `Err(_)` on missing/mismatched `request_id`, negative/out-of-range index,
///   or unexpected refusal.
pub fn parse_correlated_last_trade_index(
    message: &Message,
    expected_request_id: Option<u64>,
) -> Result<Option<u32>, String> {
    if let Err(reason) = validate_correlated_rpc_reply(message, expected_request_id, true) {
        return Err(format!("LastTradeIndex validation failed: {reason}"));
    }
    let kind = message.get_inner_message_kind();
    match kind.action {
        MostroAction::LastTradeIndex => {
            let raw = kind.trade_index();
            if raw < 0 || raw > keys::MAX_TRADE_INDEX as i64 {
                return Err(format!(
                    "LastTradeIndex value {raw} out of valid range 0..={}",
                    keys::MAX_TRADE_INDEX
                ));
            }
            if raw == 0 {
                Ok(None)
            } else {
                Ok(Some(raw as u32))
            }
        }
        MostroAction::CantDo => {
            if matches!(
                &kind.payload,
                Some(MostroPayload::CantDo(Some(CantDoReason::NotFound)))
            ) {
                Ok(None)
            } else {
                let reason = match &kind.payload {
                    Some(MostroPayload::CantDo(Some(r))) => super::helpers::cant_do_message(r),
                    _ => "Daemon refused LastTradeIndex".to_string(),
                };
                Err(reason)
            }
        }
        ref other => Err(format!("Unexpected LastTradeIndex reply action: {other:?}")),
    }
}

async fn fetch_last_trade_index_stage(
    client: &std::sync::Arc<nostr_sdk::prelude::Client>,
    target: &RestoreTarget,
    identity_keys: &nostr::key::Keys,
    pow: u8,
) -> Result<Option<u32>, String> {
    let message = flow::last_trade_index();
    let expected_req_id = message.get_inner_message_kind().request_id;
    let ephemeral_keys = Keys::generate();
    let ephemeral_pk = ephemeral_keys.public_key();
    let reply_filter = Filter::new()
        .kind(nostr::event::Kind::PrivateDirectMessage)
        .author(target.daemon_pk)
        .pubkey(ephemeral_pk)
        .since(super::client::live_since_timestamp());
    let targets: Vec<(nostr::types::RelayUrl, Vec<Filter>)> = target
        .relay_urls
        .iter()
        .map(|url| (url.clone(), vec![reply_filter.clone()]))
        .collect();

    let mut reply_watch = ReqWatcher::open(
        client.clone(),
        SubTarget::Targeted(targets),
        None,
        "mostro last_trade_index",
    )
    .await?;
    if !crate::stores::auth_store::session_current(target.session_gen) {
        reply_watch.close().await;
        return Ok(None);
    }

    if let Err(e) = send_mostro_message(
        &message,
        identity_keys,
        &ephemeral_keys,
        target.daemon_pk,
        &target.daemon_relays,
        pow,
    )
    .await
    {
        reply_watch.close().await;
        return Err(e);
    }
    if !crate::stores::auth_store::session_current(target.session_gen) {
        reply_watch.close().await;
        return Ok(None);
    }

    let watch_keys = ephemeral_keys.clone();
    let daemon_pk = target.daemon_pk;
    let (reply, _end) = reply_watch
        .wait(std::time::Duration::from_secs(20), move |event: nostr::event::Event| {
            let watch_keys = watch_keys.clone();
            async move {
                if event.kind != nostr::event::Kind::PrivateDirectMessage {
                    return None;
                }
                if !event.tags.public_keys().any(|pk| pk == ephemeral_pk) {
                    return None;
                }
                let unwrapped =
                    match unwrap_mostro_response_from(&event, &watch_keys, &daemon_pk).await {
                        Ok(Some(u)) => u,
                        _ => return None,
                    };
                if matches_last_trade_index_rpc_reply(&unwrapped.message, expected_req_id) {
                    Some(unwrapped.message)
                } else {
                    None
                }
            }
        })
        .await;
    reply_watch.close().await;

    if !crate::stores::auth_store::session_current(target.session_gen) {
        return Ok(None);
    }
    let Some(msg) = reply else {
        return Err("Daemon did not reply to LastTradeIndex within 20s".to_string());
    };
    parse_correlated_last_trade_index(&msg, expected_req_id)
}

async fn request_restore_with_retry(max_retries: u32) -> Result<(), String> {
    let session_gen = crate::stores::auth_store::session_generation();
    let mut attempt = 0;
    loop {
        if !crate::stores::auth_store::session_current(session_gen) {
            return Ok(());
        }
        attempt += 1;
        match request_restore_inner().await {
            Ok(()) => return Ok(()),
            Err(e) => {
                if !crate::stores::auth_store::session_current(session_gen) {
                    return Ok(());
                }
                if attempt >= max_retries {
                    *RESTORE_STATE.write() = RestoreState {
                        stage: RestoreStage::Failed,
                        restored_count: 0,
                        last_error: Some(format!("{e} (after {attempt} attempts)")),
                        started_at: 0,
                    };
                    persist_state();
                    return Err(e);
                }
                let delay = std::time::Duration::from_secs(2u64.pow(attempt));
                log::warn!(
                    "Restore attempt {attempt}/{max_retries} failed: {e} — retrying in {delay:?}"
                );
                crate::platform::timer::sleep(delay).await;
                if !crate::stores::auth_store::session_current(session_gen) {
                    return Ok(());
                }
            }
        }
    }
}

async fn request_restore_inner() -> Result<(), String> {
    let mostro_keys = keys::try_get().ok_or("Mostro keys not initialized")?;
    let node = node_config::try_get().ok_or("Mostro node not configured")?;
    let node_pk = super::helpers::parse_node_pubkey(&node.pubkey)
        .map_err(|e| format!("Invalid node pubkey: {e}"))?;
    let Some(client) = crate::stores::nostr_client::get_client() else {
        return Err("Nostr client not ready".to_string());
    };
    let urls: Vec<nostr::types::RelayUrl> = node
        .relays
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .collect();
    if urls.is_empty() {
        return Err("No daemon relays configured".to_string());
    }

    let expected_gen = crate::stores::auth_store::session_generation();
    let restore_gen = bump_restore_generation();
    let target = RestoreTarget {
        daemon_pubkey_hex: node_pk.to_hex(),
        daemon_pk: node_pk,
        daemon_relays: node.relays.clone(),
        relay_urls: urls.clone(),
        session_gen: expected_gen,
        restore_gen,
    };

    super::client::ensure_node_relays_connected().await;
    if !is_restore_current(&target) {
        return Ok(());
    }

    *RESTORE_STATE.write() = RestoreState {
        stage: RestoreStage::SendingRequest,
        restored_count: 0,
        last_error: None,
        started_at: 0,
    };
    persist_state();

    let message = flow::restore_session();
    let restore_req_id = message.get_inner_message_kind().request_id;
    let pow = super::client::resolve_effective_pow_for_action(
        &node,
        node_pk,
        &MostroAction::RestoreSession,
    )
    .await;
    if !is_restore_current(&target) {
        return Ok(());
    }

    // Use a fresh ephemeral outer keypair for v2 kind-14 restore traffic so
    // our long-lived identity pubkey is never exposed on public relays.
    let ephemeral_keys = Keys::generate();
    let ephemeral_pk = ephemeral_keys.public_key();
    let reply_filter = Filter::new()
        .kind(nostr::event::Kind::PrivateDirectMessage)
        .author(node_pk)
        .pubkey(ephemeral_pk)
        .since(super::client::live_since_timestamp());
    let targets: Vec<(nostr::types::RelayUrl, Vec<Filter>)> = urls
        .iter()
        .map(|url| (url.clone(), vec![reply_filter.clone()]))
        .collect();

    // Subscribe BEFORE sending so fast daemon replies are never missed.
    let reply_watch = ReqWatcher::open(
        client.clone(),
        SubTarget::Targeted(targets),
        None,
        "mostro restore_session",
    )
    .await?;
    if !is_restore_current(&target) {
        reply_watch.close().await;
        return Ok(());
    }

    if let Err(e) = send_mostro_message(
        &message,
        &mostro_keys.identity_keys,
        &ephemeral_keys,
        node_pk,
        &target.daemon_relays,
        pow,
    )
    .await
    {
        reply_watch.close().await;
        return Err(e);
    }
    if !is_restore_current(&target) {
        reply_watch.close().await;
        return Ok(());
    }

    let now = crate::platform::timestamp::now_secs() as i64;
    *RESTORE_STATE.write() = RestoreState {
        stage: RestoreStage::WaitingResponse,
        restored_count: 0,
        last_error: None,
        started_at: now,
    };
    persist_state();

    let chunk_size = node.max_orders_per_response.unwrap_or(10).max(1) as usize;
    spawn_sequential_restore_pipeline(
        client,
        reply_watch,
        ephemeral_keys,
        mostro_keys,
        target,
        restore_req_id,
        pow,
        chunk_size,
        now,
    );

    Ok(())
}

/// Bounded `limit` for the one-shot restore-reply fetch fallback.
const RESTORE_FALLBACK_LIMIT: usize = 50;

/// Pure Stage 1 reply matcher for `Action::RestoreSession` + correlated `Action::CantDo`.
///
/// Upstream `mostrod` builds `RestoreSession` replies via `Message::new_restore(...)`
/// (which carries `request_id: None`), while `manage_errors` → `enqueue_cant_do_msg`
/// echoes the caller's `request_id` on `CantDo` refusals (e.g. `MaintenanceMode`).
/// Keeping Stage 1 `RestoreSession` excluded from `request_id` matching preserves
/// compatibility with real daemons while validating `CantDo` through
/// `mostro_core::prelude::validate_response` (via [`validate_correlated_rpc_reply`]).
fn matches_restore_stage1_reply(message: &Message, expected_req_id: Option<u64>) -> bool {
    let inner = message.get_inner_message_kind();
    if inner.action == MostroAction::RestoreSession {
        return true;
    }
    inner.action == MostroAction::CantDo
        && expected_req_id.is_some()
        && validate_correlated_rpc_reply(message, expected_req_id, true).is_ok()
}

/// Pure reply matcher for `Action::Orders` RPCs (Stage 2 restore, batch/single
/// recovery, order detail refresh) delegating `request_id` validation to
/// `mostro_core::prelude::validate_response` (`P2-46`).
fn matches_orders_rpc_reply(message: &Message, expected_req_id: Option<u64>) -> bool {
    let inner = message.get_inner_message_kind();
    matches!(inner.action, MostroAction::Orders | MostroAction::CantDo)
        && validate_correlated_rpc_reply(message, expected_req_id, true).is_ok()
}

fn matches_user_info_rpc_reply(message: &Message, expected_req_id: Option<u64>) -> bool {
    let inner = message.get_inner_message_kind();
    matches!(inner.action, MostroAction::UserInfo | MostroAction::CantDo)
        && validate_correlated_rpc_reply(message, expected_req_id, true).is_ok()
}

fn matches_last_trade_index_rpc_reply(message: &Message, expected_req_id: Option<u64>) -> bool {
    let inner = message.get_inner_message_kind();
    matches!(
        inner.action,
        MostroAction::LastTradeIndex | MostroAction::CantDo
    ) && validate_correlated_rpc_reply(message, expected_req_id, true).is_ok()
}

/// One-shot targeted fetch fallback for a missed Stage 1 `RestoreSession` reply.
async fn fetch_restore_stage1_fallback(
    client: &std::sync::Arc<nostr_sdk::prelude::Client>,
    target: &RestoreTarget,
    receiver_keys: &nostr::key::Keys,
    expected_req_id: Option<u64>,
) -> Option<Message> {
    let _ = crate::stores::relay::specialty::ensure_p2p_relays_connected_for(
        client,
        &target.daemon_relays,
    )
    .await;
    if !is_restore_current(target) {
        return None;
    }
    let receiver_pk = receiver_keys.public_key();
    let filter = Filter::new()
        .kind(nostr::event::Kind::PrivateDirectMessage)
        .author(target.daemon_pk)
        .pubkey(receiver_pk)
        .limit(RESTORE_FALLBACK_LIMIT);
    let restore_targets: Vec<_> = target
        .relay_urls
        .iter()
        .map(|u| (u.clone(), vec![filter.clone()]))
        .collect();
    if restore_targets.is_empty() {
        return None;
    }
    match crate::stores::nostr_client::fetch_with_client(
        client,
        crate::stores::nostr_client::FetchTarget::Targeted(restore_targets),
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    {
        Ok(events) => {
            if !is_restore_current(target) {
                return None;
            }
            for event in events {
                let unwrapped = match unwrap_mostro_response_from(
                    &event,
                    receiver_keys,
                    &target.daemon_pk,
                )
                .await
                {
                    Ok(Some(u)) => u.message,
                    _ => continue,
                };
                if matches_restore_stage1_reply(&unwrapped, expected_req_id) {
                    return Some(unwrapped);
                }
            }
            None
        }
        Err(e) => {
            log::warn!("Mostro restore fetch fallback failed: {e}");
            None
        }
    }
}

/// Sequential 4-stage Mostro restore pipeline:
/// 1. Stage 1 (`RestoreSession`): await daemon's active orders & disputes list
///    (failing fast on correlated `CantDo`, with targeted fetch fallback on timeout).
/// 2. Stage 2 (`Action::Orders`): chunked fetch of full `SmallOrder` metadata for
///    every restored order & dispute ID.
/// 3. Stage 3 (`LastTradeIndex`): correlated fetch (`request_id` checked,
///    `0 < idx <= MAX_TRADE_INDEX`, `CantDo(NotFound)` = valid `no_history`).
/// 4. Commit & Stage 4 hydrate: advance `trade_index` BEFORE persisting restored
///    trades, apply disputes & Stage 2 enrichment tagged with the originating
///    daemon (`target`), publish, mark `RestoreStage::Done`, then run automatic
///    post-restore DM backfill (force lookback) & encrypted chat hydrate.
#[allow(clippy::too_many_arguments)]
fn spawn_sequential_restore_pipeline(
    client: std::sync::Arc<nostr_sdk::prelude::Client>,
    mut reply_watch: ReqWatcher,
    ephemeral_keys: nostr::key::Keys,
    mostro_keys: keys::MostroKeys,
    target: RestoreTarget,
    restore_req_id: Option<u64>,
    pow: u8,
    chunk_size: usize,
    expected_started_at: i64,
) {
    crate::platform::spawn::spawn_forever_catch_unwind("mostro_restore_pipeline", async move {
        let ephemeral_pk = ephemeral_keys.public_key();
        let daemon_pk = target.daemon_pk;

        // ── Stage 1: Await RestoreSession reply (30s live + targeted fallback) ──
        let watch_keys = ephemeral_keys.clone();
        let (stage1_live, _end) = reply_watch
            .wait(std::time::Duration::from_secs(30), move |event: nostr::event::Event| {
                let watch_keys = watch_keys.clone();
                async move {
                    if event.kind != nostr::event::Kind::PrivateDirectMessage {
                        return None;
                    }
                    if !event.tags.public_keys().any(|pk| pk == ephemeral_pk) {
                        return None;
                    }
                    let unwrapped =
                        match unwrap_mostro_response_from(&event, &watch_keys, &daemon_pk).await {
                            Ok(Some(u)) => u,
                            _ => return None,
                        };
                    if matches_restore_stage1_reply(&unwrapped.message, restore_req_id) {
                        Some(unwrapped.message)
                    } else {
                        None
                    }
                }
            })
            .await;
        reply_watch.close().await;

        if !is_restore_current(&target) {
            return;
        }

        let stage1_msg = match stage1_live {
            Some(msg) => Some(msg),
            None => {
                // One-shot targeted fetch fallback on ephemeral key (and identity key for legacy).
                let from_eph = fetch_restore_stage1_fallback(
                    &client,
                    &target,
                    &ephemeral_keys,
                    restore_req_id,
                )
                .await;
                if from_eph.is_some() {
                    from_eph
                } else if is_restore_current(&target) {
                    fetch_restore_stage1_fallback(
                        &client,
                        &target,
                        &mostro_keys.identity_keys,
                        restore_req_id,
                    )
                    .await
                } else {
                    None
                }
            }
        };

        if !is_restore_current(&target) {
            return;
        }

        let restore_info = match stage1_msg {
            Some(msg) => {
                let inner = msg.get_inner_message_kind();
                match (&inner.action, &inner.payload) {
                    (MostroAction::RestoreSession, Some(MostroPayload::RestoreData(info))) => {
                        info.clone()
                    }
                    (MostroAction::RestoreSession, None) => {
                        fail_restore(
                            expected_started_at,
                            "Daemon could not complete session restore right now. Tap retry.",
                        );
                        return;
                    }
                    (MostroAction::CantDo, Some(MostroPayload::CantDo(Some(reason)))) => {
                        fail_restore(
                            expected_started_at,
                            &super::helpers::cant_do_message(reason),
                        );
                        return;
                    }
                    (MostroAction::CantDo, _) => {
                        fail_restore(expected_started_at, "Daemon refused session restore.");
                        return;
                    }
                    _ => {
                        fail_restore(
                            expected_started_at,
                            "Daemon returned an unexpected restore response. Tap retry.",
                        );
                        return;
                    }
                }
            }
            None => {
                log::warn!("Restore response timed out after 30s (+fallback); transitioning to Failed");
                fail_restore(
                    expected_started_at,
                    "Restore timed out — the daemon did not reply within 30s. Tap retry.",
                );
                return;
            }
        };

        // ── Stage 2: Chunked `Action::Orders` for every restored order & dispute ID ──
        let mut all_order_ids: Vec<uuid::Uuid> = restore_info
            .restore_orders
            .iter()
            .map(|o| o.order_id)
            .collect();
        for d in &restore_info.restore_disputes {
            if !all_order_ids.contains(&d.order_id) {
                all_order_ids.push(d.order_id);
            }
        }
        let stage2_orders = fetch_stage2_orders_for_target(
            &client,
            &target,
            &mostro_keys.identity_keys,
            &all_order_ids,
            chunk_size,
            pow,
        )
        .await;

        if !is_restore_current(&target) {
            return;
        }

        // ── Stage 3: Correlated `LastTradeIndex` ──
        let remote_lti = match fetch_last_trade_index_stage(
            &client,
            &target,
            &mostro_keys.identity_keys,
            pow,
        )
        .await
        {
            Ok(idx) => {
                super::pending_retry::mark_synced();
                idx
            }
            Err(e) => {
                log::warn!("Restore Stage 3 LastTradeIndex non-fatal error: {e}");
                None
            }
        };

        if !is_restore_current(&target) {
            return;
        }

        // ── Commit: advance `trade_index` BEFORE persisting restored rows (`H22`) ──
        let stage1_max_idx = restore_info
            .restore_orders
            .iter()
            .filter(|o| o.trade_index > 0 && o.trade_index <= keys::MAX_TRADE_INDEX as i64)
            .map(|o| o.trade_index as u32)
            .chain(
                restore_info
                    .restore_disputes
                    .iter()
                    .filter(|d| d.trade_index > 0 && d.trade_index <= keys::MAX_TRADE_INDEX as i64)
                    .map(|d| d.trade_index as u32),
            )
            .chain(remote_lti)
            .max()
            .unwrap_or(0);
        let scan_floor = mostro_keys.trade_index.max(stage1_max_idx);
        let Some(precomputed_indices) = build_trade_index_map_yielding(
            &mostro_keys,
            &stage2_orders,
            scan_floor,
            target.session_gen,
        )
        .await
        else {
            return;
        };
        if !is_restore_current(&target) {
            return;
        }
        let count = commit_restored_session(
            &target,
            &mostro_keys,
            &restore_info,
            &stage2_orders,
            remote_lti,
            Some(&precomputed_indices),
        );

        let _ = trade_store::publish().await;
        if !is_restore_current(&target) {
            return;
        }

        *RESTORE_STATE.write() = RestoreState {
            stage: RestoreStage::Done,
            restored_count: count,
            last_error: None,
            started_at: 0,
        };
        persist_state();
        log::info!(
            "Mostro restore completed for daemon {} ({count} trade/dispute updates, {} Stage-2 orders)",
            target.daemon_pubkey_hex,
            stage2_orders.len()
        );

        // Enrich any still-incomplete trades from targeted kind-38383 order events.
        enrich_from_order_events_for_target(&target).await;
        if !is_restore_current(&target) {
            return;
        }

        // ── Stage 4: Automatic post-restore DM backfill (force lookback) & chat hydrate ──
        super::client::backfill_active_trades_with_force(true).await;
        if !is_restore_current(&target) {
            return;
        }
        super::client::backfill_trade_chats_for_daemon(
            &target.daemon_pubkey_hex,
            &target.daemon_relays,
        )
        .await;
    });
}

fn fail_restore(expected_started_at: i64, message: &str) {
    let current = RESTORE_STATE.peek().clone();
    if current.stage == RestoreStage::WaitingResponse
        && (expected_started_at == 0 || current.started_at == expected_started_at)
    {
        *RESTORE_STATE.write() = RestoreState {
            stage: RestoreStage::Failed,
            restored_count: 0,
            last_error: Some(message.to_string()),
            started_at: expected_started_at,
        };
        persist_state();
    }
}

async fn fetch_stage2_orders_for_target(
    client: &std::sync::Arc<nostr_sdk::prelude::Client>,
    target: &RestoreTarget,
    identity_keys: &nostr::key::Keys,
    order_ids: &[uuid::Uuid],
    chunk_size: usize,
    pow: u8,
) -> Vec<mostro_core::prelude::SmallOrder> {
    if order_ids.is_empty() {
        return Vec::new();
    }
    let mut collected = Vec::new();
    for chunk in order_ids.chunks(chunk_size.max(1)) {
        if !is_restore_current(target) {
            return Vec::new();
        }
        let ephemeral_keys = Keys::generate();
        let ephemeral_pk = ephemeral_keys.public_key();
        let reply_filter = Filter::new()
            .kind(nostr::event::Kind::PrivateDirectMessage)
            .author(target.daemon_pk)
            .pubkey(ephemeral_pk)
            .since(super::client::live_since_timestamp());
        let targets: Vec<(nostr::types::RelayUrl, Vec<Filter>)> = target
            .relay_urls
            .iter()
            .map(|url| (url.clone(), vec![reply_filter.clone()]))
            .collect();
        let mut reply_watch = match ReqWatcher::open(
            client.clone(),
            SubTarget::Targeted(targets),
            None,
            "mostro stage2 orders",
        )
        .await
        {
            Ok(w) => w,
            Err(e) => {
                log::warn!("Failed to open Stage 2 Orders reply watcher: {e}");
                continue;
            }
        };

        let message = flow::request_orders(chunk.to_vec());
        let expected_req_id = message.get_inner_message_kind().request_id;
        if let Err(e) = send_mostro_message(
            &message,
            identity_keys,
            &ephemeral_keys,
            target.daemon_pk,
            &target.daemon_relays,
            pow,
        )
        .await
        {
            reply_watch.close().await;
            log::warn!("Failed to send Stage 2 Orders request: {e}");
            continue;
        }

        let watch_keys = ephemeral_keys.clone();
        let daemon_pk = target.daemon_pk;
        let (reply, _end) = reply_watch
            .wait(std::time::Duration::from_secs(20), move |event: nostr::event::Event| {
                let watch_keys = watch_keys.clone();
                async move {
                    if event.kind != nostr::event::Kind::PrivateDirectMessage {
                        return None;
                    }
                    if !event.tags.public_keys().any(|pk| pk == ephemeral_pk) {
                        return None;
                    }
                    let unwrapped =
                        match unwrap_mostro_response_from(&event, &watch_keys, &daemon_pk).await {
                            Ok(Some(u)) => u,
                            _ => return None,
                        };
                    if matches_orders_rpc_reply(&unwrapped.message, expected_req_id) {
                        Some(unwrapped.message)
                    } else {
                        None
                    }
                }
            })
            .await;
        reply_watch.close().await;

        if !is_restore_current(target) {
            return Vec::new();
        }
        if let Some(msg) = reply
            && msg.inner_action() == Some(MostroAction::Orders)
            && let Some(MostroPayload::Orders(orders)) = &msg.get_inner_message_kind().payload
        {
            collected.extend(orders.iter().cloned());
        }
    }
    collected
}

pub async fn handle_restore_event(
    event: &nostr::event::Event,
    identity_keys: &nostr::key::Keys,
) -> bool {
    let session_gen = crate::stores::auth_store::session_generation();
    let mostro_keys = match keys::try_get() {
        Some(k) => k,
        None => return false,
    };

    // The expected daemon is resolved up front and BOTH unwrap paths below
    // authenticate against it. The standard path used to accept a reply
    // from any key that could NIP-44-encrypt to our identity — i.e. anyone
    // — so a forged `RestoreData` (order ids, statuses, trade indexes)
    // could poison the trade cache. Only `try_parse_rumor_direct` checked
    // the seal author; now the standard path does too. No config → fail
    // closed: nothing is authenticated, nothing is applied.
    let Some(expected_daemon) = super::client::configured_daemon_pubkey() else {
        log::warn!("mostro: restore reply ignored — no daemon configured to authenticate it against");
        return false;
    };

    let message = match unwrap_mostro_response_from(event, identity_keys, &expected_daemon).await {
        Ok(Some(u)) => u.message,
        Ok(None) => return false,
        Err(_) => {
            match try_parse_rumor_direct(event, identity_keys) {
                Some(msg) => msg,
                None => return false,
            }
        }
    };
    if !crate::stores::auth_store::session_current(session_gen) {
        return false;
    }

    let action = message.inner_action().unwrap_or(MostroAction::CantDo);
    handle_restore_message(action, &message, &mostro_keys)
}

/// Dispatch an already-unwrapped restore/account-channel Mostro message received
/// by `use_mostro_session` (avoiding re-unwrapping against `identity_keys` when
/// the event arrived addressed to a trade/ephemeral key).
pub fn handle_restore_message_from_session(
    action: MostroAction,
    message: &Message,
    keys: &keys::MostroKeys,
) -> bool {
    handle_restore_message(action, message, keys)
}

fn handle_restore_message(
    action: MostroAction,
    message: &Message,
    keys: &keys::MostroKeys,
) -> bool {
    match action {
        MostroAction::RestoreSession => {
            handle_restore_data(message, keys);
            true
        }
        MostroAction::LastTradeIndex => {
            handle_last_trade_index(message);
            true
        }
        MostroAction::Orders => {
            handle_orders_response(message);
            true
        }
        MostroAction::UserInfo => {
            if let Some(MostroPayload::UserInfo(info)) = &message.get_inner_message_kind().payload {
                *OWN_REPUTATION.write() = Some(info.clone());
            }
            true
        }
        _ => false,
    }
}

/// Hardened fallback parser for restore-channel replies the standard
/// unwrap rejects (e.g. legacy daemon shapes).
///
/// Security (relay-poisoning defense): the decrypted seal must parse as a
/// full kind-13 event whose id + Schnorr signature verify, and whose
/// `pubkey` equals the **configured daemon pubkey**. Without both checks a
/// malicious relay could craft a NIP-44 payload encrypted to our identity
/// key carrying attacker-chosen `RestoreData` (order ids, statuses, trade
/// indexes) and poison the local trade cache. With a daemon-signed,
/// daemon-authored, NIP-44-encrypted-to-us seal, the payload is
/// authenticated end-to-end regardless of which outer wrapper delivered it.
fn try_parse_rumor_direct(
    event: &nostr::event::Event,
    receiver_keys: &nostr::key::Keys,
) -> Option<Message> {
    let daemon_pubkey = {
        let node = super::node_config::try_get()?;
        super::parse_node_pubkey(&node.pubkey).ok()?
    };

    let seal_plaintext = nip44::decrypt(
        receiver_keys.secret_key(),
        &event.pubkey,
        &event.content,
    )
    .ok()?;

    // The seal must be a real, signed kind-13 event authored by the daemon.
    let seal: nostr::event::Event = serde_json::from_str(&seal_plaintext).ok()?;
    if seal.kind != nostr::event::Kind::Seal {
        log::debug!("restore fallback: seal kind {} is not 13", seal.kind.as_u16());
        return None;
    }
    if seal.pubkey != daemon_pubkey {
        log::debug!("restore fallback: seal author is not the configured daemon");
        return None;
    }
    if seal.verify().is_err() {
        log::debug!("restore fallback: seal id/signature verification failed");
        return None;
    }

    // Unwrap the rumor the standard way: NIP-44 keyed on the (verified)
    // seal author, then the inner kind-1 rumor's content is the message
    // tuple. Older daemons emitted the rumor JSON unencrypted inside the
    // seal — accepted here because the seal itself is already authenticated.
    let rumor_plaintext = match nip44::decrypt(
        receiver_keys.secret_key(),
        &seal.pubkey,
        seal.content.as_str(),
    ) {
        Ok(plaintext) => plaintext,
        // Older daemons emitted the rumor JSON unencrypted inside the
        // seal — accepted here because the seal itself is already
        // authenticated above.
        Err(_) => seal.content.as_str().to_string(),
    };

    let rumor: serde_json::Value = serde_json::from_str(&rumor_plaintext).ok()?;
    if rumor.get("kind")?.as_u64()? != 1 {
        log::debug!("restore fallback: rumor kind is not 1");
        return None;
    }
    let msg_content = rumor.get("content")?.as_str()?;
    Message::from_json(msg_content).ok()
}

/// Map a `RestoredDisputesInfo.status` string to an appropriate `TradeStatus`
/// (avoiding forcing already-resolved disputes back into `TradeStatus::Dispute`).
fn trade_status_from_dispute_status(
    dispute_status: &str,
    existing: Option<TradeStatus>,
) -> TradeStatus {
    match dispute_status.trim().to_ascii_lowercase().as_str() {
        "initiated" | "in-progress" => TradeStatus::Dispute,
        "settled" | "released" => TradeStatus::Settled,
        "seller-refunded" => TradeStatus::CanceledByAdmin,
        "cooperatively-canceled" => TradeStatus::CooperativelyCanceled,
        _ => existing.unwrap_or(TradeStatus::Dispute),
    }
}

/// Commit Stage 1 (`RestoreSessionInfo`), Stage 2 (`SmallOrder`s), and Stage 3
/// (`LastTradeIndex`) atomically against the originating `target` daemon:
/// 1. Advances `trade_index` FIRST across orders, disputes, and remote LTI.
/// 2. Upserts restored orders & disputes stamped with `target.daemon_pubkey_hex`
///    and `target.daemon_relays` (never reading mutable global `node_config`).
/// 3. Merges Stage 2 `SmallOrder` metadata for the same daemon.
fn commit_restored_session(
    target: &RestoreTarget,
    keys: &keys::MostroKeys,
    payload: &mostro_core::prelude::RestoreSessionInfo,
    stage2_orders: &[mostro_core::prelude::SmallOrder],
    remote_lti: Option<u32>,
    precomputed_indices: Option<&std::collections::HashMap<String, u32>>,
) -> usize {
    // 1. Advance monotonic `trade_index` BEFORE persisting restored rows (`H22`/`M13`).
    let max_order_idx = payload
        .restore_orders
        .iter()
        .filter(|o| o.trade_index > 0 && o.trade_index <= keys::MAX_TRADE_INDEX as i64)
        .map(|o| o.trade_index as u32)
        .max();
    let max_dispute_idx = payload
        .restore_disputes
        .iter()
        .filter(|d| d.trade_index > 0 && d.trade_index <= keys::MAX_TRADE_INDEX as i64)
        .map(|d| d.trade_index as u32)
        .max();
    let max_idx = [max_order_idx, max_dispute_idx, remote_lti]
        .into_iter()
        .flatten()
        .max();
    if let Some(idx) = max_idx
        && let Err(e) = keys::sync_trade_index_locked(idx)
    {
        log::warn!("Restore failed to sync trade_index to {idx}: {e}");
    }

    let mut count = 0;
    for order_info in &payload.restore_orders {
        if order_info.trade_index <= 0 || order_info.trade_index > keys::MAX_TRADE_INDEX as i64 {
            log::warn!(
                "Skipping restored order {}: invalid or non-ephemeral trade_index {} from daemon (index 0 is reserved for master identity key)",
                order_info.order_id,
                order_info.trade_index
            );
            continue;
        }
        let idx_u32 = order_info.trade_index as u32;
        let trade_key = match keys.require_ephemeral_trade_key(Some(idx_u32), None) {
            Ok(k) => k,
            Err(e) => {
                log::warn!(
                    "Failed to derive ephemeral trade key for index {}: {e}",
                    order_info.trade_index
                );
                continue;
            }
        };

        let existing = trade_store::find_by_order_id(&order_info.order_id.to_string());
        let status = status_from_daemon(
            &order_info.status,
            existing.as_ref().map(|t| t.status),
        );
        let restored_trade_pubkey = trade_key.public_key().to_hex();
        let restored_counterparty = order_info
            .counterparty_trade_pubkey
            .as_deref()
            .and_then(super::client::normalize_pubkey_hex);

        let trade = if let Some(mut t) = existing {
            let updated = trade_store::apply_status(&t, status);
            t.status = updated.status;
            t.updated_at = updated.updated_at;
            if t.terminal_at.is_none() {
                t.terminal_at = updated.terminal_at;
            }
            if t.daemon_pubkey.is_empty() {
                t.daemon_pubkey = target.daemon_pubkey_hex.clone();
            }
            if t.daemon_relays.is_empty() {
                t.daemon_relays = target.daemon_relays.clone();
            }
            let existing_key_is_valid_rotation = t
                .my_trade_pubkey
                .as_deref()
                .zip(t.trade_index)
                .is_some_and(|(cur_pk, cur_idx)| {
                    !cur_pk.eq_ignore_ascii_case(&restored_trade_pubkey)
                        && cur_idx > idx_u32
                        && keys
                            .get_trade_key_by_index(cur_idx)
                            .ok()
                            .is_some_and(|k| k.public_key().to_hex().eq_ignore_ascii_case(cur_pk))
                });
            if !existing_key_is_valid_rotation {
                t.trade_index = Some(idx_u32);
                t.my_trade_pubkey = Some(restored_trade_pubkey.clone());
            }
            if t.counterparty_pubkey.is_none() && restored_counterparty.is_some() {
                t.counterparty_pubkey = restored_counterparty;
            }
            t
        } else {
            let now = crate::platform::timestamp::now_secs() as i64;
            let is_maker_only_status = matches!(
                status,
                TradeStatus::Pending | TradeStatus::WaitingMakerBond
            );
            Trade {
                order_id: order_info.order_id.to_string(),
                d_tag: order_info.order_id.to_string(),
                maker_pubkey: if is_maker_only_status {
                    restored_trade_pubkey.clone()
                } else {
                    String::new()
                },
                my_trade_pubkey: Some(restored_trade_pubkey.clone()),
                counterparty_pubkey: restored_counterparty,
                solver_pubkey: None,
                last_request_id: None,
                role: if is_maker_only_status {
                    TradeRole::Maker
                } else {
                    TradeRole::Taker
                },
                kind: String::new(),
                fiat_amount: String::new(),
                fiat_code: String::new(),
                sats_amount: None,
                buyer_net_sats: None,
                seller_total_sats: None,
                premium: 0.0,
                payment_methods: vec![],
                status,
                created_at: now,
                updated_at: now,
                trade_index: Some(idx_u32),
                pending_hold_invoice: None,
                my_payout_invoice: None,
                needs_bond_invoice: false,
                needs_bond_payout: false,
                bond_payout_amount_sats: None,
                bond_payout_accepted: false,
                bond_payout_completed: false,
                terminal_at: if status.is_terminal() { Some(now) } else { None },
                counterparty_reputation: None,
                payer_declaration_hash: None,
                payer_declared_by_me: false,
                payer_history: None,
                cashu_escrow_locked: None,
                cashu_escrow_token: None,
                cashu_fee_token: None,
                note: None,
                min_fiat: None,
                max_fiat: None,
                dispute_id: None,
                payment_failed_attempts: None,
                payment_failed_retries_interval: None,
                payment_failed_reason: None,
                payout_proof: None,
                privacy_mode: idx_u32 == 0,
                rated: false,
                my_rating: None,
                fiat_was_sent: false,
                is_bond_invoice: None,
                bond_slashed_at: None,
                bond_payout_deadline: None,
                cancel_initiator: None,
                parent_order_id: None,
                child_order_id: None,
                next_trade_pubkey: None,
                next_trade_index: None,
                daemon_pubkey: target.daemon_pubkey_hex.clone(),
                daemon_relays: target.daemon_relays.clone(),
                expires_at: None,
                pending_rotation_pubkey: None,
                pending_rotation_index: None,
                cashu_mint_url: None,
                cashu_pm_signatures: Vec::new(),
                scruple_receive_address: None,
                scruple_txid: None,
                fixed_price_sats: None,
                daemon_fee_rate: None,
                pending_payout_invoice: None,
                add_invoice_drift_warning: None,
            }
        };

        trade_store::upsert(trade);
        count += 1;
    }

    // Apply restored disputes (`M13`): inspect `dispute_info.status`, normalize
    // `solver_pubkey`, and create a skeleton trade if the disputed order was
    // omitted from `restore_orders`.
    for dispute_info in &payload.restore_disputes {
        let oid_str = dispute_info.order_id.to_string();
        let solver_norm = dispute_info
            .solver_pubkey
            .as_deref()
            .and_then(super::client::normalize_pubkey_hex);
        if let Some(mut t) = trade_store::find_by_order_id(&oid_str) {
            t.dispute_id = Some(dispute_info.dispute_id.to_string());
            if let Some(solver) = solver_norm {
                t.solver_pubkey = Some(solver);
            }
            let target_status =
                trade_status_from_dispute_status(&dispute_info.status, Some(t.status));
            let updated = trade_store::apply_status(&t, target_status);
            t.status = updated.status;
            t.updated_at = updated.updated_at;
            if t.terminal_at.is_none() {
                t.terminal_at = updated.terminal_at;
            }
            trade_store::upsert(t);
            count += 1;
        } else if dispute_info.trade_index > 0
            && dispute_info.trade_index <= keys::MAX_TRADE_INDEX as i64
        {
            let idx_u32 = dispute_info.trade_index as u32;
            let my_pk = keys
                .require_ephemeral_trade_key(Some(idx_u32), None)
                .ok()
                .map(|k| k.public_key().to_hex());
            let target_status = trade_status_from_dispute_status(&dispute_info.status, None);
            let now = crate::platform::timestamp::now_secs() as i64;
            let t = Trade {
                order_id: oid_str.clone(),
                d_tag: oid_str,
                maker_pubkey: String::new(),
                my_trade_pubkey: my_pk,
                counterparty_pubkey: None,
                solver_pubkey: solver_norm,
                last_request_id: None,
                role: TradeRole::Taker,
                kind: String::new(),
                fiat_amount: String::new(),
                fiat_code: String::new(),
                sats_amount: None,
                buyer_net_sats: None,
                seller_total_sats: None,
                premium: 0.0,
                payment_methods: vec![],
                status: target_status,
                created_at: now,
                updated_at: now,
                trade_index: Some(idx_u32),
                pending_hold_invoice: None,
                my_payout_invoice: None,
                needs_bond_invoice: false,
                needs_bond_payout: false,
                bond_payout_amount_sats: None,
                bond_payout_accepted: false,
                bond_payout_completed: false,
                terminal_at: if target_status.is_terminal() {
                    Some(now)
                } else {
                    None
                },
                counterparty_reputation: None,
                payer_declaration_hash: None,
                payer_declared_by_me: false,
                payer_history: None,
                cashu_escrow_locked: None,
                cashu_escrow_token: None,
                cashu_fee_token: None,
                note: None,
                min_fiat: None,
                max_fiat: None,
                dispute_id: Some(dispute_info.dispute_id.to_string()),
                payment_failed_attempts: None,
                payment_failed_retries_interval: None,
                payment_failed_reason: None,
                payout_proof: None,
                privacy_mode: idx_u32 == 0,
                rated: false,
                my_rating: None,
                fiat_was_sent: false,
                is_bond_invoice: None,
                bond_slashed_at: None,
                bond_payout_deadline: None,
                cancel_initiator: None,
                parent_order_id: None,
                child_order_id: None,
                next_trade_pubkey: None,
                next_trade_index: None,
                daemon_pubkey: target.daemon_pubkey_hex.clone(),
                daemon_relays: target.daemon_relays.clone(),
                expires_at: None,
                pending_rotation_pubkey: None,
                pending_rotation_index: None,
                cashu_mint_url: None,
                cashu_pm_signatures: Vec::new(),
                scruple_receive_address: None,
                scruple_txid: None,
                fixed_price_sats: None,
                daemon_fee_rate: None,
                pending_payout_invoice: None,
                add_invoice_drift_warning: None,
            };
            trade_store::upsert(t);
            count += 1;
        }
    }

    if !stage2_orders.is_empty() {
        let _ = merge_small_orders_for_daemon_with_map(
            stage2_orders,
            Some((&target.daemon_pubkey_hex, &target.daemon_relays)),
            precomputed_indices,
        );
    }

    count
}

fn handle_restore_data(message: &Message, keys: &keys::MostroKeys) {
    let kind = message.get_inner_message_kind();
    let payload = match &kind.payload {
        Some(MostroPayload::RestoreData(info)) => info,
        None => {
            log::warn!("Daemon returned empty RestoreSession (no data / daemon timeout)");
            *RESTORE_STATE.write() = RestoreState {
                stage: RestoreStage::Failed,
                restored_count: 0,
                last_error: Some(
                    "Daemon could not complete session restore right now. Tap retry.".to_string(),
                ),
                started_at: 0,
            };
            persist_state();
            return;
        }
        _ => {
            log::debug!("RestoreSession response missing RestoreData payload");
            return;
        }
    };

    let Some(node) = node_config::try_get() else {
        return;
    };
    let Ok(daemon_pk) = super::helpers::parse_node_pubkey(&node.pubkey) else {
        return;
    };
    let target = RestoreTarget {
        daemon_pubkey_hex: daemon_pk.to_hex(),
        daemon_pk,
        daemon_relays: node.relays.clone(),
        relay_urls: node
            .relays
            .iter()
            .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
            .collect(),
        session_gen: crate::stores::auth_store::session_generation(),
        restore_gen: RESTORE_GENERATION.load(Ordering::SeqCst),
    };
    let count = commit_restored_session(&target, keys, payload, &[], None, None);

    *RESTORE_STATE.write() = RestoreState {
        stage: RestoreStage::Done,
        restored_count: count,
        last_error: None,
        started_at: 0,
    };
    persist_state();

    log::info!("Restored {count} Mostro trades (unsolicited RestoreSession)");

    let order_ids: Vec<uuid::Uuid> = payload.restore_orders.iter().map(|o| o.order_id).collect();
    let target_bg = target.clone();
    crate::platform::spawn::spawn_forever_catch_unwind("mostro_restore_unsolicited_enrich", async move {
        if !is_restore_current(&target_bg) {
            return;
        }
        let _ = trade_store::publish().await;
        if !is_restore_current(&target_bg) {
            return;
        }
        enrich_from_order_events_for_target(&target_bg).await;
    });
    request_order_details(order_ids);
}

fn handle_last_trade_index(message: &Message) {
    let kind = message.get_inner_message_kind();
    let remote_raw = kind.trade_index();
    if remote_raw < 0 || remote_raw > keys::MAX_TRADE_INDEX as i64 {
        log::warn!(
            "Ignoring out-of-range LastTradeIndex {} from daemon",
            remote_raw
        );
        return;
    }
    let remote_index = remote_raw as u32;

    if let Err(e) = keys::sync_trade_index_locked(remote_index) {
        log::warn!("Failed to sync trade index from LastTradeIndex: {e}");
    } else if let Some(k) = keys::try_get() {
        log::info!(
            "Synced trade index to {} (remote was {remote_index})",
            k.trade_index
        );
        super::pending_retry::mark_synced();
    }
}

fn request_order_details(order_ids: Vec<uuid::Uuid>) {
    if order_ids.is_empty() {
        return;
    }
    let mostro_keys = match keys::try_get() {
        Some(k) => k,
        None => return,
    };
    let node = match node_config::try_get() {
        Some(n) => n,
        None => return,
    };
    let node_pk = match super::helpers::parse_node_pubkey(&node.pubkey) {
        Ok(pk) => pk,
        Err(_) => return,
    };
    let Some(client) = crate::stores::nostr_client::get_client() else {
        return;
    };
    let urls: Vec<nostr::types::RelayUrl> = node
        .relays
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .collect();
    if urls.is_empty() {
        return;
    }

    let chunk_size = node.max_orders_per_response.unwrap_or(10).max(1) as usize;
    let identity = mostro_keys.identity_keys.clone();
    let relays = node.relays.clone();
    let node_clone = node.clone();
    let expected_gen = crate::stores::auth_store::session_generation();

    crate::platform::spawn::spawn_forever_catch_unwind("mostro_restore_stage2_orders", async move {
        let pow = resolve_effective_pow(&node_clone, node_pk).await;
        for chunk in order_ids.chunks(chunk_size) {
            if !crate::stores::auth_store::session_current(expected_gen) {
                return;
            }
            let ephemeral_keys = Keys::generate();
            let ephemeral_pk = ephemeral_keys.public_key();
            let reply_filter = Filter::new()
                .kind(nostr::event::Kind::PrivateDirectMessage)
                .author(node_pk)
                .pubkey(ephemeral_pk)
                .since(super::client::live_since_timestamp());
            let targets: Vec<(nostr::types::RelayUrl, Vec<Filter>)> = urls
                .iter()
                .map(|url| (url.clone(), vec![reply_filter.clone()]))
                .collect();

            let mut reply_watch = match ReqWatcher::open(
                client.clone(),
                SubTarget::Targeted(targets),
                None,
                "mostro stage2 orders",
            )
            .await
            {
                Ok(w) => w,
                Err(e) => {
                    log::warn!("Failed to open Stage 2 Orders reply watcher: {e}");
                    continue;
                }
            };
            if !crate::stores::auth_store::session_current(expected_gen) {
                reply_watch.close().await;
                return;
            }

            let message = flow::request_orders(chunk.to_vec());
            let expected_req_id = message.get_inner_message_kind().request_id;
            if let Err(e) = send_mostro_message(
                &message,
                &identity,
                &ephemeral_keys,
                node_pk,
                &relays,
                pow,
            )
            .await
            {
                reply_watch.close().await;
                if !crate::stores::auth_store::session_current(expected_gen) {
                    return;
                }
                log::warn!("Failed to send Stage 2 Orders request: {e}");
                super::enqueue_background_toast(
                    "Mostro restore".to_string(),
                    format!(
                        "Could not fetch full order details: {e}. \
                         Trades restored with limited info."
                    ),
                );
                continue;
            }
            if !crate::stores::auth_store::session_current(expected_gen) {
                reply_watch.close().await;
                return;
            }

            let watch_keys = ephemeral_keys.clone();
            let (reply, _end) = reply_watch
                .wait(std::time::Duration::from_secs(20), move |event: nostr::event::Event| {
                    let watch_keys = watch_keys.clone();
                    async move {
                        if event.kind != nostr::event::Kind::PrivateDirectMessage
                            && event.kind != nostr::event::Kind::GiftWrap
                        {
                            return None;
                        }
                        if !event.tags.public_keys().any(|pk| pk == ephemeral_pk) {
                            return None;
                        }
                        let unwrapped =
                            match unwrap_mostro_response_from(&event, &watch_keys, &node_pk).await {
                                Ok(Some(u)) => u,
                                _ => return None,
                            };
                        if matches_orders_rpc_reply(&unwrapped.message, expected_req_id) {
                            Some(unwrapped)
                        } else {
                            None
                        }
                    }
                })
                .await;
            reply_watch.close().await;

            if !crate::stores::auth_store::session_current(expected_gen) {
                return;
            }
            if let Some(unwrapped) = reply
                && unwrapped.message.inner_action() == Some(MostroAction::Orders)
            {
                handle_orders_response(&unwrapped.message);
            }
        }
    });
}


fn handle_orders_response(message: &Message) {
    let kind = message.get_inner_message_kind();
    let orders = match &kind.payload {
        Some(MostroPayload::Orders(small_orders)) => small_orders,
        _ => {
            log::debug!("Orders response missing Orders payload");
            return;
        }
    };

    let enriched = merge_small_orders(orders);
    if enriched > 0 {
        let expected_gen = crate::stores::auth_store::session_generation();
        crate::platform::spawn::spawn_forever_catch_unwind(
            "mostro_restore_stage2_publish",
            async move {
                if !crate::stores::auth_store::session_current(expected_gen) {
                    return;
                }
                let _ = trade_store::publish().await;
            },
        );
        log::info!("Stage 2 enriched {enriched} trades from Orders response");
    }
}

/// C5: merge a list of `SmallOrder` records (from a daemon `Orders`
/// response) into the local `TRADES` cache. Public so `apply_mostro_action`
/// can route inbound `Action::Orders` payloads through the same logic the
/// restore pipeline uses — letting a future "refresh my trades" button
/// work outside the restore context.
///
/// For each SmallOrder, finds the matching local trade by `order_id` and
/// fills in fields the daemon knows but the local cache may lack
/// (kind, fiat_code, fiat_amount, sats, payment_methods, premium, role,
/// counterparty_pubkey). Local-only fields (my_trade_pubkey, dispute_id,
/// etc.) are preserved. Unknown orders are silently skipped.
///
/// Returns the count of trades enriched. Caller is responsible for
/// triggering a NIP-78 publish if the return is > 0.
pub fn merge_small_orders(orders: &[mostro_core::prelude::SmallOrder]) -> usize {
    merge_small_orders_for_daemon(orders, None)
}

fn split_payment_methods(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect()
}

fn format_small_order_fiat_amount(small_order: &mostro_core::prelude::SmallOrder) -> String {
    if small_order.fiat_amount > 0 {
        small_order.fiat_amount.to_string()
    } else if let (Some(min), Some(max)) = (small_order.min_amount, small_order.max_amount) {
        if min == max {
            min.to_string()
        } else {
            format!("{min}-{max}")
        }
    } else {
        String::new()
    }
}

fn extract_maker_pubkey_from_small_order(
    small_order: &mostro_core::prelude::SmallOrder,
) -> Option<String> {
    let raw = match small_order.kind {
        Some(mostro_core::order::Kind::Sell) => small_order.seller_trade_pubkey.as_deref(),
        Some(mostro_core::order::Kind::Buy) => small_order.buyer_trade_pubkey.as_deref(),
        None => None,
    };
    raw.and_then(super::client::normalize_pubkey_hex)
}

/// Infer `fixed_price_sats` from a daemon `SmallOrder` ONLY while the order is
/// still `Status::Pending` with `amount > 0`.
///
/// Upstream `mostrod` sets `order.amount > 0` for market-priced orders as soon
/// as they are taken (and `SmallOrder` omits `price_from_api`), so post-take
/// `amount > 0` cannot be distinguished from a live market quote.
fn inferred_fixed_price_sats(small_order: &mostro_core::prelude::SmallOrder) -> Option<i64> {
    if small_order.status == Some(mostro_core::order::Status::Pending) && small_order.amount > 0 {
        Some(small_order.amount)
    } else {
        None
    }
}

/// Incremental, cached per-batch BIP-32 trade-pubkey scanner.
///
/// Uses `MostroKeys::get_trade_key_by_index` (backed by the cached
/// `NostrHdBranchKey`, zero PBKDF2) and advances `next_to_derive` at most once
/// across an entire batch of restored `SmallOrder`s.
struct IncrementalTradeIndexScanner<'a> {
    keys: &'a keys::MostroKeys,
    scan_end: u32,
    next_to_derive: u32,
    by_pubkey_hex: std::collections::HashMap<String, u32>,
}

impl<'a> IncrementalTradeIndexScanner<'a> {
    fn new(
        keys: &'a keys::MostroKeys,
        precomputed: Option<&std::collections::HashMap<String, u32>>,
    ) -> Self {
        let scan_end = keys
            .trade_index
            .saturating_add(50)
            .clamp(200, keys::MAX_TRADE_INDEX);
        Self {
            keys,
            scan_end,
            next_to_derive: if precomputed.is_some() {
                scan_end.saturating_add(1)
            } else {
                1
            },
            by_pubkey_hex: precomputed.cloned().unwrap_or_default(),
        }
    }

    fn find_for_order(&mut self, order: &mostro_core::prelude::SmallOrder) -> Option<u32> {
        let buyer = order
            .buyer_trade_pubkey
            .as_deref()
            .and_then(super::client::normalize_pubkey_hex);
        let seller = order
            .seller_trade_pubkey
            .as_deref()
            .and_then(super::client::normalize_pubkey_hex);
        if buyer.is_none() && seller.is_none() {
            return None;
        }
        if let Some(ref b) = buyer
            && let Some(&idx) = self.by_pubkey_hex.get(b)
        {
            return Some(idx);
        }
        if let Some(ref s) = seller
            && let Some(&idx) = self.by_pubkey_hex.get(s)
        {
            return Some(idx);
        }
        while self.next_to_derive <= self.scan_end {
            let idx = self.next_to_derive;
            self.next_to_derive = self.next_to_derive.saturating_add(1);
            if let Ok(tk) = self.keys.get_trade_key_by_index(idx) {
                let pk = tk.public_key().to_hex();
                let matched = buyer.as_deref().is_some_and(|b| b == pk)
                    || seller.as_deref().is_some_and(|s| s == pk);
                self.by_pubkey_hex.insert(pk, idx);
                if matched {
                    return Some(idx);
                }
            }
        }
        None
    }
}

/// Returns `true` when `trade` requires an HD trade-pubkey scan against
/// `small_order`: either `trade_index` is missing, OR `small_order` carries at
/// least one party trade pubkey (`buyer_trade_pubkey` / `seller_trade_pubkey`)
/// and `trade.my_trade_pubkey` matches NEITHER side.
///
/// The mismatch case occurs after a maker rotates their pre-trade pubkey
/// (`cas_rotate_maker_trade_pubkey`): the daemon moves `orders.*_pubkey`,
/// `creator_pubkey`, and `bonds.pubkey` to the new HD key WITHOUT updating
/// `orders.trade_index_*` or `users.last_trade_index`. Stage 1 `RestoreSession`
/// therefore seeds the pre-rotation index/pubkey, and Stage 2 MUST scan HD keys
/// to recover the rotated `(trade_index, my_trade_pubkey, maker_pubkey)`.
fn trade_needs_pubkey_scan_for_order(
    trade: &Trade,
    small_order: &mostro_core::prelude::SmallOrder,
) -> bool {
    if trade.trade_index.is_none() {
        return true;
    }
    let buyer = small_order
        .buyer_trade_pubkey
        .as_deref()
        .and_then(super::client::normalize_pubkey_hex);
    let seller = small_order
        .seller_trade_pubkey
        .as_deref()
        .and_then(super::client::normalize_pubkey_hex);
    if buyer.is_none() && seller.is_none() {
        return false;
    }
    let my_pk = trade
        .my_trade_pubkey
        .as_deref()
        .and_then(super::client::normalize_pubkey_hex);
    match my_pk {
        None => true,
        Some(pk) => {
            !buyer.as_deref().is_some_and(|b| b.eq_ignore_ascii_case(&pk))
                && !seller.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(&pk))
        }
    }
}

/// Cooperatively precompute `(trade_pubkey_hex -> trade_index)` for any
/// restored orders that still need trade-index discovery (including maker orders
/// whose pre-trade pubkey was rotated via `Action::TradePubkey`), yielding every
/// 64 indices on WASM so large trade histories never stall the UI thread.
///
/// Returns `None` if the auth session changed mid-scan.
async fn build_trade_index_map_yielding(
    mostro_keys: &keys::MostroKeys,
    orders: &[mostro_core::prelude::SmallOrder],
    scan_floor: u32,
    session_gen: u64,
) -> Option<std::collections::HashMap<String, u32>> {
    let mut targets: std::collections::HashSet<String> = std::collections::HashSet::new();
    for small_order in orders {
        let Some(id) = small_order.id else {
            continue;
        };
        let needs_index = trade_store::find_by_order_id(&id.to_string())
            .is_none_or(|t| trade_needs_pubkey_scan_for_order(&t, small_order));
        if !needs_index {
            continue;
        }
        if let Some(b) = small_order
            .buyer_trade_pubkey
            .as_deref()
            .and_then(super::client::normalize_pubkey_hex)
        {
            targets.insert(b);
        }
        if let Some(s) = small_order
            .seller_trade_pubkey
            .as_deref()
            .and_then(super::client::normalize_pubkey_hex)
        {
            targets.insert(s);
        }
    }
    let mut found = std::collections::HashMap::new();
    if targets.is_empty() {
        return Some(found);
    }
    let scan_end = mostro_keys
        .trade_index
        .max(scan_floor)
        .saturating_add(50)
        .clamp(200, keys::MAX_TRADE_INDEX);
    for idx in 1..=scan_end {
        if let Ok(tk) = mostro_keys.get_trade_key_by_index(idx) {
            let pk = tk.public_key().to_hex();
            if targets.remove(&pk) {
                found.insert(pk, idx);
                if targets.is_empty() {
                    break;
                }
            }
        }
        if idx % 64 == 0 {
            crate::platform::timer::sleep_ms(0).await;
            if !crate::stores::auth_store::session_current(session_gen) {
                return None;
            }
        }
    }
    Some(found)
}

/// Merge a list of `SmallOrder` records into `TRADES`, tagging newly reconstructed
/// rows with `daemon_override` when supplied (preventing cross-daemon pollution).
pub fn merge_small_orders_for_daemon(
    orders: &[mostro_core::prelude::SmallOrder],
    daemon_override: Option<(&str, &[String])>,
) -> usize {
    merge_small_orders_for_daemon_with_map(orders, daemon_override, None)
}

fn merge_small_orders_for_daemon_with_map(
    orders: &[mostro_core::prelude::SmallOrder],
    daemon_override: Option<(&str, &[String])>,
    precomputed_indices: Option<&std::collections::HashMap<String, u32>>,
) -> usize {
    let mostro_keys = match keys::try_get() {
        Some(k) => k,
        None => return 0,
    };

    let mut scanner = IncrementalTradeIndexScanner::new(&mostro_keys, precomputed_indices);
    let mut enriched = 0;
    for small_order in orders {
        let order_id = match small_order.id {
            Some(id) => id.to_string(),
            None => continue,
        };
        let mut trade = match trade_store::find_by_order_id(&order_id) {
            Some(t) => t,
            None => {
                let created = create_trade_from_small_order_with_scanner(
                    &mostro_keys,
                    &mut scanner,
                    small_order,
                    daemon_override,
                );
                if let Some(idx) = created.trade_index
                    && idx > 0
                    && let Err(e) = keys::sync_trade_index_locked(idx)
                {
                    log::warn!("Restore failed to sync discovered trade_index {idx}: {e}");
                }
                created
            }
        };

        if trade.d_tag.is_empty() {
            trade.d_tag = order_id.clone();
        }
        if trade.kind.is_empty()
            && let Some(ref k) = small_order.kind
        {
            trade.kind = k.to_string();
        }
        if trade.fiat_code.is_empty() && !small_order.fiat_code.is_empty() {
            trade.fiat_code = small_order.fiat_code.clone();
        }
        let formatted_fiat = format_small_order_fiat_amount(small_order);
        if (trade.fiat_amount.is_empty() || trade.fiat_amount == "0") && !formatted_fiat.is_empty()
        {
            trade.fiat_amount = formatted_fiat;
        }
        if trade.sats_amount.is_none() && small_order.amount > 0 {
            trade.sats_amount = Some(small_order.amount);
        }
        // Preserve any existing local `fixed_price_sats`; only infer from daemon
        // `SmallOrder` when the order is still `Status::Pending && amount > 0`.
        if trade.fixed_price_sats.is_none()
            && let Some(fixed_sats) = inferred_fixed_price_sats(small_order)
        {
            trade.fixed_price_sats = Some(fixed_sats);
        }
        if trade.maker_pubkey.is_empty()
            && let Some(maker_pk) = extract_maker_pubkey_from_small_order(small_order)
        {
            trade.maker_pubkey = maker_pk;
        }
        if trade.payment_methods.is_empty() {
            trade.payment_methods = split_payment_methods(&small_order.payment_method);
        }
        if trade.premium == 0.0 && small_order.premium != 0 {
            trade.premium = small_order.premium as f64;
        }
        if let Some(min) = small_order.min_amount {
            trade.min_fiat = Some(min as f64);
        }
        if let Some(max) = small_order.max_amount {
            trade.max_fiat = Some(max as f64);
        }
        if trade.cashu_mint_url.is_none()
            && let Some(ref raw_mint) = small_order.cashu_mint_url
            && let Ok(canon_mint) =
                nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(raw_mint)
        {
            trade.cashu_mint_url = Some(canon_mint);
        }
        if trade.expires_at.is_none()
            && let Some(exp) = small_order.expires_at
            && exp > 0
        {
            trade.expires_at = Some(exp);
        }
        if let Some((dpk, drelays)) = daemon_override {
            if trade.daemon_pubkey.is_empty() {
                trade.daemon_pubkey = dpk.to_string();
            }
            if trade.daemon_relays.is_empty() {
                trade.daemon_relays = drelays.to_vec();
            }
        }

        // Recover `(trade_index, my_trade_pubkey)` when missing OR when the
        // daemon's `SmallOrder` reflects a rotated maker trade pubkey that does
        // not match our Stage 1 / cached `my_trade_pubkey`.
        if trade_needs_pubkey_scan_for_order(&trade, small_order)
            && let Some(rot_idx) = scanner.find_for_order(small_order)
        {
            trade.trade_index = Some(rot_idx);
            if let Ok(k) = mostro_keys.get_trade_key_by_index(rot_idx) {
                trade.my_trade_pubkey = Some(k.public_key().to_hex());
            }
            trade.pending_rotation_pubkey = None;
            trade.pending_rotation_index = None;
            if let Err(e) = keys::sync_trade_index_locked(rot_idx) {
                log::warn!("Restore failed to sync rotated trade_index {rot_idx}: {e}");
            }
        }

        let role = derive_role_with_pubkey(
            &mostro_keys,
            trade.trade_index,
            trade.my_trade_pubkey.as_deref(),
            small_order,
        );
        if role != trade.role {
            trade.role = role;
        }

        // Keep `maker_pubkey` authoritative with the daemon's `SmallOrder`
        // (including after a maker `Action::TradePubkey` rotation).
        if let Some(maker_pk) = extract_maker_pubkey_from_small_order(small_order) {
            trade.maker_pubkey = maker_pk;
        } else if role == TradeRole::Maker
            && trade.maker_pubkey.is_empty()
            && let Some(ref my_pk) = trade.my_trade_pubkey
        {
            trade.maker_pubkey = my_pk.clone();
        }

        let counterparty_matches_self = trade
            .counterparty_pubkey
            .as_deref()
            .zip(trade.my_trade_pubkey.as_deref())
            .is_some_and(|(cp, mp)| cp.eq_ignore_ascii_case(mp));
        if trade.counterparty_pubkey.is_none() || counterparty_matches_self {
            trade.counterparty_pubkey = derive_counterparty(&role, small_order);
        }

        // Monotonically apply daemon-reported `status` (preserving `terminal_at`).
        if let Some(s) = small_order.status {
            let mapped = status_from_daemon(&s.to_string(), Some(trade.status));
            let updated = trade_store::apply_status(&trade, mapped);
            trade.status = updated.status;
            trade.updated_at = updated.updated_at;
            if trade.terminal_at.is_none() {
                trade.terminal_at = updated.terminal_at;
            }
        }

        trade_store::upsert(trade);
        enriched += 1;
    }
    enriched
}

#[cfg_attr(not(test), allow(dead_code))]
fn derive_role(
    mostro_keys: &keys::MostroKeys,
    trade_index: Option<u32>,
    order: &mostro_core::prelude::SmallOrder,
) -> TradeRole {
    derive_role_with_pubkey(mostro_keys, trade_index, None, order)
}

fn derive_role_with_pubkey(
    mostro_keys: &keys::MostroKeys,
    trade_index: Option<u32>,
    known_my_pk: Option<&str>,
    order: &mostro_core::prelude::SmallOrder,
) -> TradeRole {
    let my_pk = known_my_pk
        .and_then(super::client::normalize_pubkey_hex)
        .unwrap_or_else(|| match trade_index {
            Some(idx) => match mostro_keys.get_trade_key_by_index(idx) {
                Ok(k) => k.public_key().to_hex(),
                Err(_) => mostro_keys.identity_keys.public_key().to_hex(),
            },
            None => mostro_keys.identity_keys.public_key().to_hex(),
        });
    let buyer_norm = order
        .buyer_trade_pubkey
        .as_deref()
        .and_then(super::client::normalize_pubkey_hex);
    let seller_norm = order
        .seller_trade_pubkey
        .as_deref()
        .and_then(super::client::normalize_pubkey_hex);
    let is_buyer = buyer_norm
        .as_deref()
        .is_some_and(|pk| pk.eq_ignore_ascii_case(&my_pk));
    let is_seller = seller_norm
        .as_deref()
        .is_some_and(|pk| pk.eq_ignore_ascii_case(&my_pk));

    match order.kind {
        Some(mostro_core::order::Kind::Buy) => {
            if is_buyer {
                TradeRole::Maker
            } else {
                TradeRole::Taker
            }
        }
        Some(mostro_core::order::Kind::Sell) => {
            if is_seller {
                TradeRole::Maker
            } else if is_buyer {
                TradeRole::Taker
            } else {
                TradeRole::Maker
            }
        }
        _ => TradeRole::Taker,
    }
}

fn derive_counterparty(
    role: &TradeRole,
    order: &mostro_core::prelude::SmallOrder,
) -> Option<String> {
    let buyer_pk = order
        .buyer_trade_pubkey
        .as_deref()
        .and_then(super::client::normalize_pubkey_hex);
    let seller_pk = order
        .seller_trade_pubkey
        .as_deref()
        .and_then(super::client::normalize_pubkey_hex);

    let is_buy_order = matches!(order.kind, Some(mostro_core::order::Kind::Buy));

    match role {
        TradeRole::Maker => {
            if is_buy_order {
                seller_pk
            } else {
                buyer_pk
            }
        }
        TradeRole::Taker => {
            if is_buy_order {
                buyer_pk
            } else {
                seller_pk
            }
        }
    }
}

#[cfg(test)]
fn derive_my_trade_index(
    mostro_keys: &keys::MostroKeys,
    order: &mostro_core::prelude::SmallOrder,
) -> Option<u32> {
    let mut scanner = IncrementalTradeIndexScanner::new(mostro_keys, None);
    scanner.find_for_order(order)
}

#[cfg(test)]
fn create_trade_from_small_order(
    mostro_keys: &keys::MostroKeys,
    small_order: &mostro_core::prelude::SmallOrder,
    daemon_override: Option<(&str, &[String])>,
) -> Trade {
    let mut scanner = IncrementalTradeIndexScanner::new(mostro_keys, None);
    create_trade_from_small_order_with_scanner(
        mostro_keys,
        &mut scanner,
        small_order,
        daemon_override,
    )
}

fn create_trade_from_small_order_with_scanner(
    mostro_keys: &keys::MostroKeys,
    scanner: &mut IncrementalTradeIndexScanner<'_>,
    small_order: &mostro_core::prelude::SmallOrder,
    daemon_override: Option<(&str, &[String])>,
) -> Trade {
    let my_idx = scanner.find_for_order(small_order);
    let my_trade_pubkey = match my_idx {
        Some(idx) => mostro_keys
            .get_trade_key_by_index(idx)
            .ok()
            .map(|k| k.public_key().to_hex()),
        None if mostro_keys.privacy_mode => {
            Some(mostro_keys.identity_keys.public_key().to_hex())
        }
        None => None,
    };
    let role = derive_role_with_pubkey(
        mostro_keys,
        my_idx,
        my_trade_pubkey.as_deref(),
        small_order,
    );
    let now = crate::platform::timestamp::now_secs() as i64;
    let status_str = small_order
        .status
        .map(|s| s.to_string())
        .unwrap_or_else(|| "pending".to_string());
    let status = status_from_daemon(&status_str, None);
    let oid_str = small_order.id.map(|i| i.to_string()).unwrap_or_default();
    let (daemon_pubkey, daemon_relays) = match daemon_override {
        Some((dpk, drelays)) => (dpk.to_string(), drelays.to_vec()),
        None => (
            node_config::try_get()
                .map(|c| c.pubkey)
                .unwrap_or_default(),
            node_config::try_get()
                .map(|c| c.relays)
                .unwrap_or_default(),
        ),
    };
    Trade {
        order_id: oid_str.clone(),
        d_tag: oid_str,
        maker_pubkey: extract_maker_pubkey_from_small_order(small_order).unwrap_or_default(),
        my_trade_pubkey,
        counterparty_pubkey: derive_counterparty(&role, small_order),
        solver_pubkey: None,
        last_request_id: None,
        role,
        kind: small_order.kind.map(|k| k.to_string()).unwrap_or_default(),
        fiat_amount: format_small_order_fiat_amount(small_order),
        fiat_code: small_order.fiat_code.clone(),
        sats_amount: if small_order.amount > 0 {
            Some(small_order.amount)
        } else {
            None
        },
        buyer_net_sats: None,
        seller_total_sats: None,
        premium: small_order.premium as f64,
        payment_methods: split_payment_methods(&small_order.payment_method),
        status,
        created_at: now,
        updated_at: now,
        trade_index: my_idx,
        pending_hold_invoice: None,
        my_payout_invoice: None,
        needs_bond_invoice: false,
        needs_bond_payout: false,
        bond_payout_amount_sats: None,
        bond_payout_accepted: false,
        bond_payout_completed: false,
        terminal_at: if status.is_terminal() { Some(now) } else { None },
        counterparty_reputation: None,
        payer_declaration_hash: None,
        payer_declared_by_me: false,
        payer_history: None,
        cashu_escrow_locked: None,
        cashu_escrow_token: None,
        cashu_fee_token: None,
        note: None,
        min_fiat: small_order.min_amount.map(|m| m as f64),
        max_fiat: small_order.max_amount.map(|m| m as f64),
        dispute_id: None,
        payment_failed_attempts: None,
        payment_failed_retries_interval: None,
        payment_failed_reason: None,
        payout_proof: None,
        privacy_mode: my_idx.is_none() || my_idx == Some(0),
        rated: false,
        my_rating: None,
        fiat_was_sent: false,
        is_bond_invoice: None,
        bond_slashed_at: None,
        bond_payout_deadline: None,
        cancel_initiator: None,
        parent_order_id: None,
        child_order_id: None,
        next_trade_pubkey: None,
        next_trade_index: None,
        daemon_pubkey,
        daemon_relays,
        expires_at: small_order.expires_at.filter(|&e| e > 0),
        pending_rotation_pubkey: None,
        pending_rotation_index: None,
        cashu_mint_url: small_order
            .cashu_mint_url
            .as_deref()
            .and_then(|u| nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(u).ok()),
        cashu_pm_signatures: Vec::new(),
        scruple_receive_address: None,
        scruple_txid: None,
        fixed_price_sats: inferred_fixed_price_sats(small_order),
        daemon_fee_rate: None,
        pending_payout_invoice: None,
        add_invoice_drift_warning: None,
    }
}

/// Batch-recover multiple order UUIDs in a single `Action::Orders` request
/// (avoids sequential 1-by-1 20s timeouts during `MostroMyTrades` self-heal).
pub async fn recover_orders_batch(order_ids: Vec<uuid::Uuid>) -> Result<usize, String> {
    if order_ids.is_empty() {
        return Ok(0);
    }
    let mostro_keys = keys::try_get().ok_or("Mostro keys not initialized")?;
    let node = node_config::try_get().ok_or("Mostro node not configured")?;
    let daemon_pk = super::helpers::parse_node_pubkey(&node.pubkey)
        .map_err(|e| format!("Invalid daemon pubkey: {e}"))?;
    let Some(client) = crate::stores::nostr_client::get_client() else {
        return Err("Nostr client not ready".to_string());
    };
    let urls: Vec<nostr::types::RelayUrl> = node
        .relays
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .collect();
    if urls.is_empty() {
        return Err("No daemon relays configured".to_string());
    }

    let expected_gen = crate::stores::auth_store::session_generation();
    super::client::ensure_node_relays_connected().await;
    if !crate::stores::auth_store::session_current(expected_gen) {
        return Ok(0);
    }
    let message = flow::request_orders(order_ids);
    let expected_req_id = message.get_inner_message_kind().request_id;
    let pow = super::client::resolve_effective_pow_for_action(
        &node,
        daemon_pk,
        &MostroAction::Orders,
    )
    .await;
    if !crate::stores::auth_store::session_current(expected_gen) {
        return Ok(0);
    }

    let ephemeral_keys = Keys::generate();
    let ephemeral_pk = ephemeral_keys.public_key();
    let reply_filter = Filter::new()
        .kind(nostr::event::Kind::PrivateDirectMessage)
        .author(daemon_pk)
        .pubkey(ephemeral_pk)
        .since(super::client::live_since_timestamp());
    let targets: Vec<(nostr::types::RelayUrl, Vec<Filter>)> = urls
        .iter()
        .map(|url| (url.clone(), vec![reply_filter.clone()]))
        .collect();
    let mut reply_watch = ReqWatcher::open(
        client,
        SubTarget::Targeted(targets),
        None,
        "mostro recover_orders_batch",
    )
    .await?;
    if !crate::stores::auth_store::session_current(expected_gen) {
        reply_watch.close().await;
        return Ok(0);
    }

    if let Err(e) = send_mostro_message(
        &message,
        &mostro_keys.identity_keys,
        &ephemeral_keys,
        daemon_pk,
        &node.relays,
        pow,
    )
    .await
    {
        reply_watch.close().await;
        return Err(e);
    }
    if !crate::stores::auth_store::session_current(expected_gen) {
        reply_watch.close().await;
        return Ok(0);
    }

    let watch_keys = ephemeral_keys.clone();
    let (reply, _end) = reply_watch
        .wait(std::time::Duration::from_secs(20), move |event: nostr::event::Event| {
            let watch_keys = watch_keys.clone();
            async move {
                if event.kind != nostr::event::Kind::GiftWrap
                    && event.kind != nostr::event::Kind::PrivateDirectMessage
                {
                    return None;
                }
                if !event.tags.public_keys().any(|pk| pk == ephemeral_pk) {
                    return None;
                }
                let unwrapped =
                    match unwrap_mostro_response_from(&event, &watch_keys, &daemon_pk).await {
                        Ok(Some(u)) => u,
                        _ => return None,
                    };
                if matches_orders_rpc_reply(&unwrapped.message, expected_req_id) {
                    Some(unwrapped)
                } else {
                    None
                }
            }
        })
        .await;
    reply_watch.close().await;

    if !crate::stores::auth_store::session_current(expected_gen) {
        return Ok(0);
    }

    let Some(unwrapped) = reply else {
        return Err("Daemon did not reply to batch order recovery within 20s".to_string());
    };
    let inner = unwrapped.message.get_inner_message_kind();
    match &inner.action {
        MostroAction::Orders => {
            let orders = match &inner.payload {
                Some(MostroPayload::Orders(list)) => list.as_slice(),
                _ => &[],
            };
            let Some(precomputed) = build_trade_index_map_yielding(
                &mostro_keys,
                orders,
                mostro_keys.trade_index,
                expected_gen,
            )
            .await
            else {
                return Ok(0);
            };
            if !crate::stores::auth_store::session_current(expected_gen) {
                return Ok(0);
            }
            let daemon_hex = daemon_pk.to_hex();
            let count = merge_small_orders_for_daemon_with_map(
                orders,
                Some((&daemon_hex, &node.relays)),
                Some(&precomputed),
            );
            if count > 0 && crate::stores::auth_store::session_current(expected_gen) {
                let _ = trade_store::publish().await;
            }
            Ok(count)
        }
        MostroAction::CantDo => {
            if let Some(MostroPayload::CantDo(Some(reason))) = &inner.payload {
                Err(super::helpers::cant_do_message(reason))
            } else {
                Err("Daemon refused batch order recovery".to_string())
            }
        }
        other => Err(format!("Unexpected daemon response: {other:?}")),
    }
}

/// Recover a single order by ID via the daemon's `Action::Orders`
/// (identity-gated, NO status filter — returns the order in ANY state as
/// long as the requester's master identity is on the order). Reconstructs a
/// local `Trade` record that was lost (e.g. after a client-side data bug),
/// letting the user view/cancel a listing they own but can no longer see.
///
/// Uses the proven request/reply pattern from `create_order.rs`: **subscribe
/// before send** (so the REQ is open when the reply lands), then watch it
/// racing a timeout (`ReqWatcher`). The daemon replies to
/// `event.sender` (the rumor author = the identity key here), so the
/// filter is `#p=identity`. Surfaces `CantDo::NotFound` distinctly from a
/// timeout/relay problem.
#[allow(deprecated)] // Transport::GiftWrap: v1 must keep working until mostrod 0.19
pub async fn recover_order_by_id(order_id: uuid::Uuid) -> Result<usize, String> {
    let node = node_config::try_get().ok_or("Mostro node not configured")?;
    recover_order_by_id_on(order_id, &node).await
}

/// Recover a single order by ID against an explicit hosting daemon config
/// (`M4` — lets `TradeDetail` and `OrderDetailBody` sync/recover orders hosted
/// on a non-active daemon without switching daemons first).
pub async fn recover_order_by_id_on(
    order_id: uuid::Uuid,
    node: &node_config::MostroNodeConfig,
) -> Result<usize, String> {
    let mostro_keys = keys::try_get().ok_or("Mostro keys not initialized")?;
    let daemon_pk = super::helpers::parse_node_pubkey(&node.pubkey)
        .map_err(|e| format!("Invalid daemon pubkey: {e}"))?;
    let Some(client) = crate::stores::nostr_client::get_client() else {
        return Err("Nostr client not ready".to_string());
    };
    let urls: Vec<nostr::types::RelayUrl> = node
        .relays
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .collect();
    if urls.is_empty() {
        return Err("No daemon relays configured".to_string());
    }

    let expected_gen = crate::stores::auth_store::session_generation();
    let _ = crate::stores::relay::specialty::ensure_p2p_relays_connected_for(
        &client,
        &node.relays,
    )
    .await;
    if !crate::stores::auth_store::session_current(expected_gen) {
        return Ok(0);
    }
    let message = flow::request_orders(vec![order_id]);
    let expected_req_id = message.get_inner_message_kind().request_id;
    let pow = super::client::resolve_effective_pow_for_action(
        node,
        daemon_pk,
        &MostroAction::Orders,
    )
    .await;
    if !crate::stores::auth_store::session_current(expected_gen) {
        return Ok(0);
    }

    let ephemeral_keys = Keys::generate();
    let ephemeral_pk = ephemeral_keys.public_key();
    let reply_filter = Filter::new()
        .kind(nostr::event::Kind::PrivateDirectMessage)
        .author(daemon_pk)
        .pubkey(ephemeral_pk)
        .since(super::client::live_since_timestamp());

    let targets: Vec<(nostr::types::RelayUrl, Vec<Filter>)> = urls
        .iter()
        .map(|url| (url.clone(), vec![reply_filter.clone()]))
        .collect();
    let mut reply_watch = ReqWatcher::open(
        client.clone(),
        SubTarget::Targeted(targets),
        None,
        "mostro recover_order_by_id",
    )
    .await?;
    if !crate::stores::auth_store::session_current(expected_gen) {
        reply_watch.close().await;
        return Ok(0);
    }

    if let Err(e) = send_mostro_message(
        &message,
        &mostro_keys.identity_keys,
        &ephemeral_keys,
        daemon_pk,
        &node.relays,
        pow,
    )
    .await
    {
        reply_watch.close().await;
        return Err(e);
    }
    if !crate::stores::auth_store::session_current(expected_gen) {
        reply_watch.close().await;
        return Ok(0);
    }

    let watch_keys = ephemeral_keys.clone();
    let (reply, reply_end) = reply_watch
        .wait(std::time::Duration::from_secs(20), move |event: nostr::event::Event| {
            let watch_keys = watch_keys.clone();
            async move {
                if event.kind != nostr::event::Kind::PrivateDirectMessage {
                    return None;
                }
                if !event.tags.public_keys().any(|pk| pk == ephemeral_pk) {
                    return None;
                }
                let unwrapped =
                    match unwrap_mostro_response_from(&event, &watch_keys, &daemon_pk).await {
                        Ok(Some(u)) => u,
                        _ => return None,
                    };
                if !matches_orders_rpc_reply(&unwrapped.message, expected_req_id) {
                    return None;
                }
                let action = unwrapped
                    .message
                    .inner_action()
                    .unwrap_or(MostroAction::CantDo);
                log::info!("recover_order_by_id: received daemon reply action={action:?}");
                Some(unwrapped)
            }
        })
        .await;
    reply_watch.close().await;

    if !crate::stores::auth_store::session_current(expected_gen) {
        return Ok(0);
    }

    let unwrapped = match reply {
        Some(unwrapped) => unwrapped,
        None if reply_end == WatchEnd::StreamClosed => {
            return Err(
                "Notification stream closed before the daemon replied — retry.".to_string(),
            );
        }
        None => {
            return Err(
                "Daemon did not reply within 20s — the request may not have reached it \
                 (relay/PoW/transport). Retry, or verify your Mostro daemon connection."
                    .to_string(),
            );
        }
    };

    let action = unwrapped
        .message
        .inner_action()
        .unwrap_or(MostroAction::CantDo);
    match action {
        MostroAction::Orders => {
            let daemon_hex = daemon_pk.to_hex();
            if let Some(MostroPayload::Orders(orders)) =
                &unwrapped.message.get_inner_message_kind().payload
            {
                let Some(precomputed) = build_trade_index_map_yielding(
                    &mostro_keys,
                    orders,
                    mostro_keys.trade_index,
                    expected_gen,
                )
                .await
                else {
                    return Ok(0);
                };
                if !crate::stores::auth_store::session_current(expected_gen) {
                    return Ok(0);
                }
                let count = merge_small_orders_for_daemon_with_map(
                    orders,
                    Some((&daemon_hex, &node.relays)),
                    Some(&precomputed),
                );
                if count > 0 && crate::stores::auth_store::session_current(expected_gen) {
                    let _ = trade_store::publish().await;
                }
            }
            if !crate::stores::auth_store::session_current(expected_gen) {
                return Ok(0);
            }
            if trade_store::find_by_order_id(&order_id.to_string()).is_some() {
                log::info!("Recovered Mostro order {order_id} by ID on daemon {daemon_hex}");
                Ok(1)
            } else {
                Err(
                    "Daemon replied Orders but it did not contain this order id.".to_string(),
                )
            }
        }
        MostroAction::CantDo => {
            let kind = unwrapped.message.get_inner_message_kind();
            let reason = match &kind.payload {
                Some(MostroPayload::CantDo(r)) => r.clone(),
                _ => None,
            };
            match reason {
                Some(CantDoReason::NotFound) => Err(
                    "The daemon doesn't recognize your Mostro identity as the owner of this \
                     order. Your Mostro mnemonic or HD identity epoch may differ."
                        .to_string(),
                ),
                Some(other) => Err(format!("Daemon refused: {other:?}")),
                None => Err("Daemon refused (CantDo, no reason).".to_string()),
            }
        }
        other => Err(format!("Unexpected daemon reply: {other:?}")),
    }
}

/// After restoring trades from `target`, fetch targeted kind-38383 events from
/// `target.daemon_relays` ONLY (never `Auto` fallback) to fill in any remaining
/// missing fields — without ever overwriting `maker_pubkey` with the daemon pubkey.
async fn enrich_from_order_events_for_target(target: &RestoreTarget) {
    let trades = trade_store::TRADES.peek().clone();
    let order_ids: Vec<String> = trades
        .iter()
        .filter(|t| {
            (t.daemon_pubkey.is_empty()
                || t.daemon_pubkey.eq_ignore_ascii_case(&target.daemon_pubkey_hex))
                && (t.kind.is_empty() || t.fiat_amount.is_empty())
                && uuid::Uuid::parse_str(&t.order_id).is_ok()
        })
        .map(|t| t.order_id.clone())
        .collect();
    if order_ids.is_empty() || target.daemon_relays.is_empty() {
        return;
    }

    let filter = Filter::new()
        .kind(nostr::event::Kind::Custom(38383))
        .author(target.daemon_pk)
        .identifiers(order_ids.clone())
        .limit(order_ids.len());

    let events = match super::client::fetch_from_daemon_relays(
        &target.daemon_relays,
        vec![filter],
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    {
        Ok(events) => events,
        Err(e) => {
            log::warn!("Failed to batch-fetch order events for enrichment: {e}");
            return;
        }
    };

    if !is_restore_current(target) {
        return;
    }

    let mut enriched = 0;
    for event in events.iter() {
        if let Ok(order) = crate::utils::nip69::parse_p2p_order(event)
            && let Some(mut trade) = trade_store::find_by_order_id(&order.order_id)
        {
            if trade.kind.is_empty() {
                trade.kind = order.order_type.as_str().to_string();
            }
            if trade.fiat_amount.is_empty() {
                trade.fiat_amount = match &order.fiat_amount {
                    crate::utils::nip69::FiatAmount::Fixed(amt) => format!("{amt}"),
                    crate::utils::nip69::FiatAmount::Range { min, max } => {
                        format!("{min}-{max}")
                    }
                };
            }
            if trade.fiat_code.is_empty() {
                trade.fiat_code = order.currency.clone();
            }
            // Note: `order.pubkey` is the Mostro DAEMON pubkey (author of kind-38383),
            // NEVER the human maker's pubkey — do not assign it to `trade.maker_pubkey`.
            if trade.payment_methods.is_empty() {
                trade.payment_methods = order.payment_methods.clone();
            }
            if trade.sats_amount.is_none() && order.amount_sats > 0 {
                trade.sats_amount = Some(order.amount_sats as i64);
            }
            if trade.d_tag.is_empty() {
                trade.d_tag = order.order_id.clone();
            }
            if trade.expires_at.is_none() {
                trade.expires_at = order.expires_at.map(|t| t as i64);
            }
            if trade.cashu_mint_url.is_none()
                && let Some(ref raw_mint) = order.cashu_mint_url
                && let Ok(canon_mint) =
                    nostrblue_protocol::cashu_types::canonicalize_escrow_mint_url(raw_mint)
            {
                trade.cashu_mint_url = Some(canon_mint);
            }
            trade_store::upsert(trade);
            enriched += 1;
        }
    }

    if enriched > 0 && is_restore_current(target) {
        let _ = trade_store::publish().await;
        log::info!("Enriched {enriched} restored trades from targeted kind-38383 order events");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a `MostroKeys` from the canonical test mnemonic, with a
    /// trade_index high enough that indices 1..=3 are "used".
    fn test_keys(privacy_mode: bool) -> keys::MostroKeys {
        let words = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let id = nostrblue_protocol::wallet_keys::derive_nostr_hd_key(words, None, keys::MOSTRO_ACCOUNT, 0, 0).unwrap();
        let trade_branch = nostrblue_protocol::wallet_keys::NostrHdBranchKey::from_mnemonic(
            words,
            None,
            keys::MOSTRO_ACCOUNT,
            0,
        )
        .unwrap();
        keys::MostroKeys {
            mnemonic: crate::utils::zeroize_string::ZeroizeString(words.to_string()),
            trade_index: 5,
            identity_keys: id.clone(),
            storage_keys: id,
            identity_epoch: 0,
            identity_epoch_seq: 0,
            owner_pubkey_hex: None,
            privacy_mode,
            trade_branch,
        }
    }

    /// Phase 4 hardening: a forged restore fallback event (attacker-crafted
    /// NIP-44 payload carrying an unsigned seal) must be rejected — the seal
    /// must carry a valid id + Schnorr signature AND be authored by the
    /// configured daemon pubkey. Otherwise a malicious relay could poison
    /// the local trade cache with attacker-chosen RestoreData.
    #[tokio::test]
    async fn restore_fallback_rejects_forged_seal() {
        // GlobalSignal access needs a Dioxus runtime on this thread.
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        let receiver = nostr::key::Keys::generate();
        let attacker = nostr::key::Keys::generate();
        let daemon = nostr::key::Keys::generate();

        // Point the node config at the real daemon. Built via serde (not
        // `MostroNodeConfig::new`, which stamps `now_secs()` — wasm-gated
        // under the `web` feature and panics in native tests).
        let node: super::node_config::MostroNodeConfig = serde_json::from_value(
            serde_json::json!({
                "version": super::node_config::NODE_CONFIG_VERSION,
                "pubkey": daemon.public_key().to_hex(),
                "relays": ["wss://relay.example"],
                "updated_at": 0_u64,
            }),
        )
        .unwrap();
        *super::node_config::MOSTRO_NODE_CONFIG.write() = Some(node);

        let message_json = r#"{"restore":{"version":2,"request_id":null,"id":null,"action":"last-trade-index","payload":null}}"#;
        let rumor_json = serde_json::json!({
            "id": "0".repeat(64),
            "pubkey": attacker.public_key().to_hex(),
            "created_at": 1,
            "kind": 1,
            "tags": [],
            "content": message_json,
            "sig": "0".repeat(64),
        });

        // Case 1: seal with a bogus signature authored by the attacker.
        let forged_seal = serde_json::json!({
            "id": "0".repeat(64),
            "pubkey": attacker.public_key().to_hex(),
            "created_at": 1,
            "kind": 13,
            "tags": [],
            "content": rumor_json.to_string(),
            "sig": "0".repeat(64),
        });
        let ct = nostr::nips::nip44::encrypt(
            attacker.secret_key(),
            &receiver.public_key(),
            forged_seal.to_string(),
            nostr::nips::nip44::Version::V2,
        )
        .unwrap();
        let outer = nostr::event::EventBuilder::new(nostr::event::Kind::GiftWrap, ct)
            .tag(nostr::prelude::Tag::public_key(receiver.public_key()))
            .finalize_async(&attacker)
            .await
            .unwrap();
        assert!(
            try_parse_rumor_direct(&outer, &receiver).is_none(),
            "forged seal (bad sig) must be rejected"
        );

        // Case 2: VALIDLY signed seal, but authored by the attacker rather
        // than the configured daemon — must still be rejected.
        let rumor_event = nostr::event::EventBuilder::new(nostr::event::Kind::TextNote, message_json)
            .custom_created_at(nostr::types::time::Timestamp::from(1))
            .finalize_async(&attacker)
            .await
            .unwrap();
        let seal_ct = nostr::nips::nip44::encrypt(
            attacker.secret_key(),
            &receiver.public_key(),
            serde_json::to_string(&rumor_event).unwrap(),
            nostr::nips::nip44::Version::V2,
        )
        .unwrap();
        let valid_seal = nostr::event::EventBuilder::new(nostr::event::Kind::Seal, seal_ct)
            .custom_created_at(nostr::types::time::Timestamp::from(1))
            .finalize_async(&attacker)
            .await
            .unwrap();
        let ct2 = nostr::nips::nip44::encrypt(
            attacker.secret_key(),
            &receiver.public_key(),
            serde_json::to_string(&valid_seal).unwrap(),
            nostr::nips::nip44::Version::V2,
        )
        .unwrap();
        let outer2 = nostr::event::EventBuilder::new(nostr::event::Kind::GiftWrap, ct2)
            .tag(nostr::prelude::Tag::public_key(receiver.public_key()))
            .finalize_async(&attacker)
            .await
            .unwrap();
        assert!(
            try_parse_rumor_direct(&outer2, &receiver).is_none(),
            "validly-signed seal from a non-daemon author must be rejected"
        );

        *super::node_config::MOSTRO_NODE_CONFIG.write() = None;
    }

    /// Phase 4 hardening positive case: a daemon-signed, daemon-authored
    /// kind-13 seal (the wire form mostro's v1 transport produces) parses
    /// through the fallback.
    #[tokio::test]
    async fn restore_fallback_accepts_daemon_signed_seal() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        let receiver = nostr::key::Keys::generate();
        let ephemeral = nostr::key::Keys::generate();
        let daemon = nostr::key::Keys::generate();

        let node: super::node_config::MostroNodeConfig = serde_json::from_value(
            serde_json::json!({
                "version": super::node_config::NODE_CONFIG_VERSION,
                "pubkey": daemon.public_key().to_hex(),
                "relays": ["wss://relay.example"],
                "updated_at": 0_u64,
            }),
        )
        .unwrap();
        *super::node_config::MOSTRO_NODE_CONFIG.write() = Some(node);

        let message_json = r#"{"restore":{"version":2,"request_id":null,"id":null,"action":"last-trade-index","payload":null}}"#;
        let rumor_event = nostr::event::EventBuilder::new(nostr::event::Kind::TextNote, message_json)
            .custom_created_at(nostr::types::time::Timestamp::from(1))
            .finalize_async(&daemon)
            .await
            .unwrap();
        let seal_ct = nostr::nips::nip44::encrypt(
            daemon.secret_key(),
            &receiver.public_key(),
            serde_json::to_string(&rumor_event).unwrap(),
            nostr::nips::nip44::Version::V2,
        )
        .unwrap();
        let seal = nostr::event::EventBuilder::new(nostr::event::Kind::Seal, seal_ct)
            .custom_created_at(nostr::types::time::Timestamp::from(1))
            .finalize_async(&daemon)
            .await
            .unwrap();
        let outer_ct = nostr::nips::nip44::encrypt(
            ephemeral.secret_key(),
            &receiver.public_key(),
            serde_json::to_string(&seal).unwrap(),
            nostr::nips::nip44::Version::V2,
        )
        .unwrap();
        let outer = nostr::event::EventBuilder::new(nostr::event::Kind::GiftWrap, outer_ct)
            .tag(nostr::prelude::Tag::public_key(receiver.public_key()))
            .custom_created_at(nostr::types::time::Timestamp::from(1))
            .finalize_async(&ephemeral)
            .await
            .unwrap();

        let parsed = try_parse_rumor_direct(&outer, &receiver)
            .expect("daemon-signed seal must parse");
        assert_eq!(
            parsed.inner_action(),
            Some(MostroAction::LastTradeIndex)
        );

        *super::node_config::MOSTRO_NODE_CONFIG.write() = None;
    }

    /// S2 regression: the STANDARD unwrap path (`handle_restore_event`'s
    /// first branch) must refuse a `RestoreSession` reply sealed by anyone
    /// other than the configured daemon. Before the fix only the fallback
    /// parser checked the seal author, so a forged `RestoreData` — valid
    /// NIP-44 to our identity key, attacker-chosen order ids/statuses/trade
    /// indexes — went straight into `handle_restore_message`.
    ///
    /// Pure: exercises the exact call `handle_restore_event` makes, with
    /// the daemon key passed explicitly, so no Dioxus runtime is needed.
    #[tokio::test]
    #[allow(deprecated)]
    async fn restore_standard_unwrap_refuses_forged_reply() {
        let identity = nostr::key::Keys::generate();
        let attacker = nostr::key::Keys::generate();
        let daemon = nostr::key::Keys::generate();
        let expected_daemon = daemon.public_key();

        let forged_reply = Message::new_restore(Some(MostroPayload::RestoreData(
            mostro_core::prelude::RestoreSessionInfo::default(),
        )));
        async fn wrap(
            forged_reply: &Message,
            sender: &nostr::key::Keys,
            identity: &nostr::key::Keys,
        ) -> Result<nostr::event::Event, mostro_core::error::MostroError> {
            mostro_core::transport::wrap_message_with(
                Transport::Nip44Direct,
                forged_reply,
                sender,
                sender,
                identity.public_key(),
                WrapOptions {
                    pow: 0,
                    expiration: Some(Timestamp::now() + 86_400),
                    signed: true,
                },
            )
            .await
        }

        // Attacker-sealed reply: structurally valid, addressed to us, and
        // still refused by the standard path.
        let forged = wrap(&forged_reply, &attacker, &identity).await.expect("wrap");
        let err = unwrap_mostro_response_from(&forged, &identity, &expected_daemon)
            .await
            .expect_err("forged restore reply must be refused");
        assert!(err.contains("not the configured daemon"), "{err}");

        // Daemon-sealed reply: accepted, and carries the restore action.
        let legit = wrap(&forged_reply, &daemon, &identity).await.expect("wrap");
        let unwrapped = unwrap_mostro_response_from(&legit, &identity, &expected_daemon)
            .await
            .expect("daemon restore reply must be accepted")
            .expect("addressed to the identity key");
        assert_eq!(unwrapped.identity, expected_daemon);
        assert_eq!(unwrapped.sender, expected_daemon);
        assert_eq!(
            unwrapped.message.inner_action(),
            Some(MostroAction::RestoreSession)
        );
        assert!(matches!(
            unwrapped.message.get_inner_message_kind().payload,
            Some(MostroPayload::RestoreData(_))
        ));
    }

    #[test]
    fn test_derive_role_buy_order_maker() {
        // Regression: the OLD derive_role compared buyer_trade_pubkey (a
        // per-trade derived key, NIP-06 index >= 1) against the IDENTITY key
        // (index 0), which never matches → buy-order makers were mislabeled
        // Taker on restore Stage 2 enrichment.
        let mk = test_keys(false);
        let maker_pk = mk.get_trade_key_by_index(1).unwrap().public_key().to_hex();
        let order = mostro_core::prelude::SmallOrder {
            kind: Some(mostro_core::order::Kind::Buy),
            buyer_trade_pubkey: Some(maker_pk),
            ..Default::default()
        };
        assert_eq!(
            derive_role(&mk, Some(1), &order),
            TradeRole::Maker,
            "buy-order maker (we are the buyer) must derive Maker"
        );
    }

    #[test]
    fn test_derive_role_sell_order_maker() {
        let mk = test_keys(false);
        let maker_pk = mk.get_trade_key_by_index(1).unwrap().public_key().to_hex();
        let order = mostro_core::prelude::SmallOrder {
            kind: Some(mostro_core::order::Kind::Sell),
            seller_trade_pubkey: Some(maker_pk),
            ..Default::default()
        };
        assert_eq!(
            derive_role(&mk, Some(1), &order),
            TradeRole::Maker,
            "sell-order maker (we are the seller) must derive Maker"
        );
    }

    #[test]
    fn test_derive_role_taker_of_sell() {
        let mk = test_keys(false);
        let our_pk = mk.get_trade_key_by_index(2).unwrap().public_key().to_hex();
        let order = mostro_core::prelude::SmallOrder {
            kind: Some(mostro_core::order::Kind::Sell),
            buyer_trade_pubkey: Some(our_pk), // we're the buyer → taker
            seller_trade_pubkey: Some("a".repeat(64)),
            ..Default::default()
        };
        assert_eq!(
            derive_role(&mk, Some(2), &order),
            TradeRole::Taker,
            "taking a sell order (we are the buyer) must derive Taker"
        );
    }

    #[test]
    fn test_derive_role_privacy_mode_uses_identity_key() {
        // Privacy mode: trade_index is None on the wire; the identity key IS
        // the trade key. derive_role must fall back to the identity key and
        // still derive the correct role.
        let mk = test_keys(true);
        let id_pk = mk.identity_keys.public_key().to_hex();
        let order = mostro_core::prelude::SmallOrder {
            kind: Some(mostro_core::order::Kind::Buy),
            buyer_trade_pubkey: Some(id_pk),
            ..Default::default()
        };
        assert_eq!(derive_role(&mk, None, &order), TradeRole::Maker);
    }

    #[test]
    fn test_derive_my_trade_index_finds_matching_key() {
        let mk = test_keys(false);
        let pk_at_3 = mk.get_trade_key_by_index(3).unwrap().public_key().to_hex();
        let order = mostro_core::prelude::SmallOrder {
            seller_trade_pubkey: Some(pk_at_3),
            ..Default::default()
        };
        assert_eq!(derive_my_trade_index(&mk, &order), Some(3));
    }

    #[test]
    fn test_derive_my_trade_index_none_when_not_ours() {
        let mk = test_keys(false);
        let order = mostro_core::prelude::SmallOrder {
            buyer_trade_pubkey: Some("9".repeat(64)),
            ..Default::default()
        };
        assert_eq!(derive_my_trade_index(&mk, &order), None);
    }

    #[test]
    fn test_derive_my_trade_index_privacy_mode_none() {
        let mk = test_keys(true);
        let id_pk = mk.identity_keys.public_key().to_hex();
        let order = mostro_core::prelude::SmallOrder {
            buyer_trade_pubkey: Some(id_pk),
            ..Default::default()
        };
        assert_eq!(derive_my_trade_index(&mk, &order), None);
    }

    #[test]
    fn test_status_from_daemon_pending() {
        assert_eq!(status_from_daemon("pending", None), TradeStatus::Pending);
    }

    #[test]
    fn test_status_from_daemon_active() {
        assert_eq!(status_from_daemon("active", None), TradeStatus::Active);
    }

    #[test]
    fn test_status_from_daemon_fiat_sent() {
        assert_eq!(
            status_from_daemon("fiat-sent", None),
            TradeStatus::FiatSent
        );
    }

    #[test]
    fn test_status_from_daemon_success() {
        assert_eq!(status_from_daemon("success", None), TradeStatus::Success);
    }

    #[test]
    fn test_status_from_daemon_canceled() {
        assert_eq!(status_from_daemon("canceled", None), TradeStatus::Canceled);
    }

    #[test]
    fn test_status_from_daemon_dispute() {
        assert_eq!(status_from_daemon("dispute", None), TradeStatus::Dispute);
    }

    #[test]
    fn test_status_from_daemon_payment_failed() {
        assert_eq!(
            status_from_daemon("payment-failed", None),
            TradeStatus::PaymentFailed
        );
    }

    #[test]
    fn test_status_from_daemon_waiting_buyer_invoice() {
        assert_eq!(
            status_from_daemon("waiting-buyer-invoice", None),
            TradeStatus::WaitingBuyerInvoice
        );
    }

    #[test]
    fn test_status_from_daemon_waiting_payment() {
        assert_eq!(
            status_from_daemon("waiting-payment", None),
            TradeStatus::WaitingSellerToPay
        );
    }

    /// Phase 2.2 (M3): unknown statuses preserve the existing trade status
    /// rather than regressing to Pending. This avoids surfacing false
    /// "Pending" badges if the daemon adds a new status we don't recognize.
    #[test]
    fn test_status_from_daemon_unknown_preserves_existing() {
        assert_eq!(
            status_from_daemon("something-unknown", Some(TradeStatus::Active)),
            TradeStatus::Active,
            "unknown status with existing must preserve existing"
        );
        assert_eq!(
            status_from_daemon("something-unknown", None),
            TradeStatus::Pending,
            "unknown status with no existing falls back to Pending"
        );
    }

    #[test]
    fn test_status_from_daemon_cooperatively_canceled() {
        assert_eq!(
            status_from_daemon("cooperatively-canceled", None),
            TradeStatus::CooperativelyCanceled
        );
    }

    #[test]
    fn test_status_from_daemon_canceled_by_admin() {
        assert_eq!(
            status_from_daemon("canceled-by-admin", None),
            TradeStatus::CanceledByAdmin
        );
    }

    #[test]
    fn test_status_from_daemon_waiting_taker_bond() {
        assert_eq!(
            status_from_daemon("waiting-taker-bond", None),
            TradeStatus::WaitingTakerBond
        );
    }

    /// Phase 2.2 (M1): `"in-progress"` is the live-trade state BETWEEN
    /// Active and FiatSent, NOT Dispute. The previous mapping surfaced a
    /// false "in dispute" badge for active trades on restore.
    #[test]
    fn test_status_from_daemon_in_progress_maps_to_active() {
        assert_eq!(
            status_from_daemon("in-progress", None),
            TradeStatus::Active,
            "in-progress must map to Active, not Dispute"
        );
    }

    /// Phase 2.2: `"completed-by-admin"` continues to map to `Success`
    /// (admin completed a successful trade — terminal).
    #[test]
    fn test_status_from_daemon_completed_by_admin_maps_to_success() {
        assert_eq!(
            status_from_daemon("completed-by-admin", None),
            TradeStatus::Success
        );
    }

    /// Phase 2.2 (M2): `"settled-by-admin"` now maps to `Settled` (was
    /// `Success`) to stay consistent with `apply_mostro_action`'s
    /// `AdminSettled → Settled` mapping. `Settled` is intentionally
    /// non-terminal so a subsequent `PaymentFailed` from the daemon's
    /// `do_payment` step can still transition the trade correctly. If we
    /// jumped straight to terminal `Success` here, the action-driven
    /// update and the restore-driven update would land on different
    /// statuses.
    #[test]
    fn test_status_from_daemon_settled_by_admin_maps_to_settled() {
        assert_eq!(
            status_from_daemon("settled-by-admin", None),
            TradeStatus::Settled,
            "settled-by-admin must map to Settled, not Success"
        );
    }

    /// Phase 2.2: `"settled-hold-invoice"` (the canonical "seller released,
    /// payout in flight" status) continues to map to `Settled`.
    #[test]
    fn test_status_from_daemon_settled_hold_invoice() {
        assert_eq!(
            status_from_daemon("settled-hold-invoice", None),
            TradeStatus::Settled
        );
    }

    /// Phase 2.2: `"waiting-maker-bond"` now maps to `WaitingMakerBond`
    /// (was collapsed to `WaitingBond`, losing the maker/taker
    /// distinction).
    #[test]
    fn test_status_from_daemon_waiting_maker_bond() {
        assert_eq!(
            status_from_daemon("waiting-maker-bond", None),
            TradeStatus::WaitingMakerBond,
            "waiting-maker-bond must preserve the maker distinction"
        );
    }

    #[test]
    fn test_restore_state_default() {
        let state = RestoreState::default();
        assert_eq!(state.stage, RestoreStage::Idle);
        assert_eq!(state.restored_count, 0);
        assert!(state.last_error.is_none());
        assert_eq!(state.started_at, 0);
    }

    #[test]
    fn test_restore_state_serde_roundtrip() {
        let state = RestoreState {
            stage: RestoreStage::Done,
            restored_count: 5,
            last_error: Some("timeout".to_string()),
            started_at: 1_700_000_000,
        };
        let json = serde_json::to_string(&state).unwrap();
        let parsed: RestoreState = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.stage, RestoreStage::Done);
        assert_eq!(parsed.restored_count, 5);
        assert_eq!(parsed.last_error, Some("timeout".to_string()));
        assert_eq!(parsed.started_at, 1_700_000_000);
    }

    #[test]
    fn test_parse_correlated_last_trade_index_and_dispute_status_mapping() {
        use mostro_core::message::MessageKind;

        // Matching request_id returns Ok(Some(idx)).
        let ok_msg = Message::Restore(MessageKind::new(
            None,
            Some(77),
            Some(42),
            MostroAction::LastTradeIndex,
            None,
        ));
        assert_eq!(parse_correlated_last_trade_index(&ok_msg, Some(77)), Ok(Some(42)));

        // Mismatched or missing request_id must be rejected (`H22`).
        assert!(parse_correlated_last_trade_index(&ok_msg, Some(99)).is_err());
        let missing_req = Message::Restore(MessageKind::new(
            None,
            None,
            Some(42),
            MostroAction::LastTradeIndex,
            None,
        ));
        assert!(parse_correlated_last_trade_index(&missing_req, Some(77)).is_err());

        // CantDo(NotFound) maps cleanly to Ok(None) (fresh identity with zero trades).
        let not_found = Message::CantDo(MessageKind::new(
            None,
            Some(77),
            None,
            MostroAction::CantDo,
            Some(MostroPayload::CantDo(Some(CantDoReason::NotFound))),
        ));
        assert_eq!(parse_correlated_last_trade_index(&not_found, Some(77)), Ok(None));

        // Out-of-range trade_index > MAX_TRADE_INDEX must be rejected.
        let overflow = Message::Restore(MessageKind::new(
            None,
            Some(77),
            Some(i64::from(keys::MAX_TRADE_INDEX) + 1),
            MostroAction::LastTradeIndex,
            None,
        ));
        assert!(parse_correlated_last_trade_index(&overflow, Some(77)).is_err());

        // Resolved restored disputes must not regress back to TradeStatus::Dispute (`H21`).
        assert_eq!(trade_status_from_dispute_status("initiated", None), TradeStatus::Dispute);
        assert_eq!(trade_status_from_dispute_status("in-progress", None), TradeStatus::Dispute);
        assert_eq!(trade_status_from_dispute_status("settled", None), TradeStatus::Settled);
        assert_eq!(trade_status_from_dispute_status("released", None), TradeStatus::Settled);
        assert_eq!(
            trade_status_from_dispute_status("seller-refunded", None),
            TradeStatus::CanceledByAdmin
        );
        assert_eq!(
            trade_status_from_dispute_status("cooperatively-canceled", None),
            TradeStatus::CooperativelyCanceled
        );
        assert_eq!(
            trade_status_from_dispute_status("  Cooperatively-Canceled ", Some(TradeStatus::Dispute)),
            TradeStatus::CooperativelyCanceled
        );
    }

    #[test]
    fn test_fixed_price_sats_inferred_only_when_pending_and_preserved_on_merge() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());
        let mk = test_keys(false);
        let pending_fixed = mostro_core::prelude::SmallOrder {
            id: Some(uuid::Uuid::new_v4()),
            kind: Some(mostro_core::order::Kind::Sell),
            status: Some(mostro_core::order::Status::Pending),
            amount: 50_000,
            fiat_code: "USD".to_string(),
            fiat_amount: 50,
            ..Default::default()
        };
        assert_eq!(inferred_fixed_price_sats(&pending_fixed), Some(50_000));
        let created_pending_fixed = create_trade_from_small_order(&mk, &pending_fixed, None);
        assert_eq!(created_pending_fixed.fixed_price_sats, Some(50_000));

        let pending_market = mostro_core::prelude::SmallOrder {
            status: Some(mostro_core::order::Status::Pending),
            amount: 0,
            ..pending_fixed.clone()
        };
        assert_eq!(inferred_fixed_price_sats(&pending_market), None);

        // Post-take `amount > 0` may be a live market quote — must NOT infer `fixed_price_sats`.
        let active_quoted = mostro_core::prelude::SmallOrder {
            status: Some(mostro_core::order::Status::Active),
            amount: 49_500,
            ..pending_fixed.clone()
        };
        assert_eq!(inferred_fixed_price_sats(&active_quoted), None);
        let created_active = create_trade_from_small_order(&mk, &active_quoted, None);
        assert_eq!(created_active.fixed_price_sats, None);

        // Merging an Active SmallOrder into an existing local Trade must preserve
        // the local trade's captured `fixed_price_sats`.
        *keys::MOSTRO_KEYS.write() = keys::MostroKeyState::Ready(mk);
        let oid = uuid::Uuid::new_v4();
        let mut local = Trade::new_pending(
            oid.to_string(),
            "daemon".to_string(),
            "maker".to_string(),
            TradeRole::Maker,
            "sell".to_string(),
            "50".to_string(),
            "USD".to_string(),
            Some(50_000),
            0.0,
            vec!["Wise".to_string()],
            Some(1),
        );
        local.fixed_price_sats = Some(50_000);
        trade_store::replace_all_trades(vec![local]);

        let active_reply = mostro_core::prelude::SmallOrder {
            id: Some(oid),
            kind: Some(mostro_core::order::Kind::Sell),
            status: Some(mostro_core::order::Status::Active),
            amount: 49_500,
            fiat_code: "USD".to_string(),
            fiat_amount: 50,
            ..Default::default()
        };
        assert_eq!(merge_small_orders(&[active_reply]), 1);
        let merged = trade_store::find_by_order_id(&oid.to_string()).expect("merged trade");
        assert_eq!(
            merged.fixed_price_sats,
            Some(50_000),
            "existing local fixed_price_sats must survive daemon restore merge"
        );
        assert_eq!(merged.status, TradeStatus::Active);

        trade_store::clear_memory();
        keys::clear_memory();
    }

    #[test]
    fn test_matches_restore_stage1_reply_accepts_none_success_and_correlated_cant_do() {
        use mostro_core::message::MessageKind;

        let req = flow::restore_session();
        let rid = req
            .get_inner_message_kind()
            .request_id
            .expect("restore_session must set request_id");

        // Upstream `mostrod` success reply uses `Message::new_restore(...)` (`request_id: None`).
        let ok_reply = Message::new_restore(Some(MostroPayload::RestoreData(
            mostro_core::prelude::RestoreSessionInfo::default(),
        )));
        assert_eq!(ok_reply.get_inner_message_kind().request_id, None);
        assert!(matches_restore_stage1_reply(&ok_reply, Some(rid)));

        // Upstream `mostrod` `CantDo` echoes the caller's `request_id` for fast-fail.
        let matching_cant_do = Message::cant_do(
            None,
            Some(rid),
            Some(MostroPayload::CantDo(Some(CantDoReason::MaintenanceMode))),
        );
        assert!(matches_restore_stage1_reply(&matching_cant_do, Some(rid)));

        // Uncorrelated `CantDo` (wrong request_id or None) must NOT fast-fail our restore.
        let other_cant_do = Message::cant_do(
            None,
            Some(rid.wrapping_add(1)),
            Some(MostroPayload::CantDo(Some(CantDoReason::NotFound))),
        );
        assert!(!matches_restore_stage1_reply(&other_cant_do, Some(rid)));
        let no_id_cant_do = Message::cant_do(
            None,
            None,
            Some(MostroPayload::CantDo(Some(CantDoReason::NotFound))),
        );
        assert!(!matches_restore_stage1_reply(&no_id_cant_do, Some(rid)));

        // Unrelated action must not match Stage 1.
        let lti = Message::Restore(MessageKind::new(
            None,
            Some(rid),
            Some(5),
            MostroAction::LastTradeIndex,
            None,
        ));
        assert!(!matches_restore_stage1_reply(&lti, Some(rid)));
    }

    #[test]
    fn test_p2_46_orders_and_user_info_matchers_enforce_validate_response() {
        use mostro_core::message::MessageKind;

        let req = flow::request_orders(vec![uuid::Uuid::new_v4()]);
        let rid = req
            .get_inner_message_kind()
            .request_id
            .expect("request_orders must set request_id");

        // Exact matching `request_id` on `Orders` and `CantDo` passes.
        let ok_orders = Message::new_order(
            None,
            Some(rid),
            None,
            MostroAction::Orders,
            Some(MostroPayload::Orders(Vec::new())),
        );
        assert!(matches_orders_rpc_reply(&ok_orders, Some(rid)));
        let ok_cant_do = Message::cant_do(
            None,
            Some(rid),
            Some(MostroPayload::CantDo(Some(CantDoReason::NotFound))),
        );
        assert!(matches_orders_rpc_reply(&ok_cant_do, Some(rid)));

        // `request_id: None` or mismatched `request_id` on `Orders` / `CantDo` MUST be rejected!
        let missing_id_orders = Message::new_order(
            None,
            None,
            None,
            MostroAction::Orders,
            Some(MostroPayload::Orders(Vec::new())),
        );
        assert!(!matches_orders_rpc_reply(&missing_id_orders, Some(rid)));
        let wrong_id_orders = Message::new_order(
            None,
            Some(rid.wrapping_add(1)),
            None,
            MostroAction::Orders,
            Some(MostroPayload::Orders(Vec::new())),
        );
        assert!(!matches_orders_rpc_reply(&wrong_id_orders, Some(rid)));
        let missing_id_cant_do = Message::cant_do(
            None,
            None,
            Some(MostroPayload::CantDo(Some(CantDoReason::NotFound))),
        );
        assert!(!matches_orders_rpc_reply(&missing_id_cant_do, Some(rid)));

        // Unsolicited push action (`SendDm` with `request_id: None`) MUST be rejected.
        let dm = Message::new_order(None, None, None, MostroAction::SendDm, None);
        assert!(!matches_orders_rpc_reply(&dm, Some(rid)));

        // `UserInfo` enforces exact `request_id` as well.
        let ok_user_info = Message::Restore(MessageKind::new(
            None,
            Some(rid),
            None,
            MostroAction::UserInfo,
            Some(MostroPayload::UserInfo(mostro_core::user::UserInfo::default())),
        ));
        let missing_user_info = Message::Restore(MessageKind::new(
            None,
            None,
            None,
            MostroAction::UserInfo,
            Some(MostroPayload::UserInfo(mostro_core::user::UserInfo::default())),
        ));
        assert!(matches_user_info_rpc_reply(&ok_user_info, Some(rid)));
        assert!(!matches_user_info_rpc_reply(&missing_user_info, Some(rid)));
    }

    #[test]
    fn test_stage1_skeleton_sets_maker_role_for_pending_and_waiting_maker_bond() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        let mk = test_keys(false);
        *keys::MOSTRO_KEYS.write() = keys::MostroKeyState::Ready(mk.clone());
        trade_store::clear_memory();

        let daemon = nostr::key::Keys::generate();
        let target = RestoreTarget {
            daemon_pubkey_hex: daemon.public_key().to_hex(),
            daemon_pk: daemon.public_key(),
            daemon_relays: vec!["wss://relay.example".to_string()],
            relay_urls: vec![],
            session_gen: crate::stores::auth_store::session_generation(),
            restore_gen: RESTORE_GENERATION.load(Ordering::SeqCst),
        };

        let oid_pending = uuid::Uuid::new_v4();
        let oid_maker_bond = uuid::Uuid::new_v4();
        let oid_active = uuid::Uuid::new_v4();
        let payload = mostro_core::prelude::RestoreSessionInfo {
            restore_orders: vec![
                mostro_core::prelude::RestoredOrdersInfo {
                    order_id: oid_pending,
                    trade_index: 1,
                    status: "pending".to_string(),
                    counterparty_trade_pubkey: None,
                },
                mostro_core::prelude::RestoredOrdersInfo {
                    order_id: oid_maker_bond,
                    trade_index: 2,
                    status: "waiting-maker-bond".to_string(),
                    counterparty_trade_pubkey: None,
                },
                mostro_core::prelude::RestoredOrdersInfo {
                    order_id: oid_active,
                    trade_index: 3,
                    status: "active".to_string(),
                    counterparty_trade_pubkey: None,
                },
            ],
            restore_disputes: vec![],
        };

        let count = commit_restored_session(&target, &mk, &payload, &[], None, None);
        assert_eq!(count, 3);

        let t_pending = trade_store::find_by_order_id(&oid_pending.to_string()).unwrap();
        assert_eq!(t_pending.role, TradeRole::Maker);
        assert_eq!(
            t_pending.maker_pubkey,
            t_pending.my_trade_pubkey.clone().unwrap()
        );

        let t_bond = trade_store::find_by_order_id(&oid_maker_bond.to_string()).unwrap();
        assert_eq!(t_bond.role, TradeRole::Maker);
        assert_eq!(t_bond.maker_pubkey, t_bond.my_trade_pubkey.clone().unwrap());

        let t_active = trade_store::find_by_order_id(&oid_active.to_string()).unwrap();
        assert_eq!(t_active.role, TradeRole::Taker);

        trade_store::clear_memory();
        keys::clear_memory();
    }

    #[tokio::test]
    async fn test_rotated_maker_fresh_device_restore_recovers_hd_key_and_bumps_trade_index() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());

        // Simulate a fresh device starting at trade_index = 1 with only the mnemonic.
        let mut mk = test_keys(false);
        mk.trade_index = 1;
        let k2_hex = mk.get_trade_key_by_index(2).unwrap().public_key().to_hex();
        let k5_hex = mk.get_trade_key_by_index(5).unwrap().public_key().to_hex();
        assert_ne!(k2_hex, k5_hex);

        *keys::MOSTRO_KEYS.write() = keys::MostroKeyState::Ready(mk.clone());
        trade_store::clear_memory();

        let daemon = nostr::key::Keys::generate();
        let session_gen = crate::stores::auth_store::session_generation();
        let target = RestoreTarget {
            daemon_pubkey_hex: daemon.public_key().to_hex(),
            daemon_pk: daemon.public_key(),
            daemon_relays: vec!["wss://relay.example".to_string()],
            relay_urls: vec![],
            session_gen,
            restore_gen: RESTORE_GENERATION.load(Ordering::SeqCst),
        };

        // Daemon commit 033a685 semantics:
        // Maker created Sell order at index 2, then rotated trade pubkey to index 5 (k5).
        // `orders.trade_index_seller` and `users.last_trade_index` remain 2, while
        // `orders.seller_trade_pubkey` and `orders.creator_pubkey` moved to k5.
        let oid = uuid::Uuid::new_v4();
        let stage1 = mostro_core::prelude::RestoreSessionInfo {
            restore_orders: vec![mostro_core::prelude::RestoredOrdersInfo {
                order_id: oid,
                trade_index: 2,
                status: "pending".to_string(),
                counterparty_trade_pubkey: None,
            }],
            restore_disputes: vec![],
        };
        let stage2 = vec![mostro_core::prelude::SmallOrder {
            id: Some(oid),
            kind: Some(mostro_core::order::Kind::Sell),
            status: Some(mostro_core::order::Status::Pending),
            amount: 100_000,
            fiat_code: "USD".to_string(),
            fiat_amount: 100,
            seller_trade_pubkey: Some(k5_hex.clone()),
            buyer_trade_pubkey: None,
            ..Default::default()
        }];

        // Step A: Fresh device (empty TRADES) — build_trade_index_map_yielding + commit_restored_session.
        let precomputed = build_trade_index_map_yielding(&mk, &stage2, 2, session_gen)
            .await
            .expect("scan must complete");
        assert_eq!(precomputed.get(&k5_hex), Some(&5));

        let count = commit_restored_session(
            &target,
            &mk,
            &stage1,
            &stage2,
            Some(2),
            Some(&precomputed),
        );
        assert_eq!(count, 1);

        let restored = trade_store::find_by_order_id(&oid.to_string()).expect("restored trade");
        assert_eq!(restored.trade_index, Some(5));
        assert_eq!(restored.my_trade_pubkey.as_deref(), Some(k5_hex.as_str()));
        assert_eq!(restored.maker_pubkey, k5_hex);
        assert_eq!(restored.role, TradeRole::Maker);
        assert!(restored.pending_rotation_pubkey.is_none());
        assert!(restored.pending_rotation_index.is_none());
        assert_eq!(
            keys::try_get().unwrap().trade_index,
            6,
            "trade_index must advance past rotated index 5 to 6"
        );

        // Step B: Existing cached trade still pointing at pre-rotation (index 2, k2) with
        // pending_rotation_* populated — BOTH build_trade_index_map_yielding AND
        // merge_small_orders_for_daemon_with_map must detect the mismatch against k5,
        // recover index 5, clear pending_rotation_*, update maker_pubkey, and bump trade_index.
        let mut stale_mk = test_keys(false);
        stale_mk.trade_index = 3;
        *keys::MOSTRO_KEYS.write() = keys::MostroKeyState::Ready(stale_mk.clone());

        let mut stale_local = Trade::new_pending_at(
            1_700_000_000,
            oid.to_string(),
            oid.to_string(),
            k2_hex.clone(),
            TradeRole::Maker,
            "sell".to_string(),
            "100".to_string(),
            "USD".to_string(),
            Some(100_000),
            0.0,
            vec!["Wise".to_string()],
            Some(2),
        );
        stale_local.my_trade_pubkey = Some(k2_hex.clone());
        stale_local.pending_rotation_pubkey = Some(k5_hex.clone());
        stale_local.pending_rotation_index = Some(5);
        trade_store::replace_all_trades(vec![stale_local]);

        let precomputed_b = build_trade_index_map_yielding(&stale_mk, &stage2, 3, session_gen)
            .await
            .expect("scan must trigger even when cached trade has non-None trade_index");
        assert_eq!(precomputed_b.get(&k5_hex), Some(&5));

        let enriched = merge_small_orders_for_daemon_with_map(
            &stage2,
            Some((&target.daemon_pubkey_hex, &target.daemon_relays)),
            Some(&precomputed_b),
        );
        assert_eq!(enriched, 1);

        let healed = trade_store::find_by_order_id(&oid.to_string()).expect("healed trade");
        assert_eq!(healed.trade_index, Some(5));
        assert_eq!(healed.my_trade_pubkey.as_deref(), Some(k5_hex.as_str()));
        assert_eq!(healed.maker_pubkey, k5_hex);
        assert!(healed.pending_rotation_pubkey.is_none());
        assert!(healed.pending_rotation_index.is_none());
        assert_eq!(keys::try_get().unwrap().trade_index, 6);

        trade_store::clear_memory();
        keys::clear_memory();
    }

    #[test]
    fn test_commit_restored_session_skips_trade_index_zero_and_filters_untrusted_mints() {
        let vdom = dioxus::prelude::VirtualDom::new(|| dioxus::prelude::rsx! { div {} });
        let _rt_guard = dioxus::core::RuntimeGuard::new(vdom.runtime());
        trade_store::clear_memory();
        let mk = test_keys(false);
        *keys::MOSTRO_KEYS.write() = keys::MostroKeyState::Ready(mk.clone());

        let oid_zero = uuid::Uuid::new_v4();
        let oid_valid = uuid::Uuid::new_v4();
        let daemon_keys = nostr::key::Keys::generate();
        let target = RestoreTarget {
            daemon_pubkey_hex: daemon_keys.public_key().to_hex(),
            daemon_pk: daemon_keys.public_key(),
            daemon_relays: vec!["wss://relay.example.com".to_string()],
            relay_urls: vec![],
            session_gen: crate::stores::auth_store::session_generation(),
            restore_gen: RESTORE_GENERATION.load(Ordering::SeqCst),
        };
        let payload = mostro_core::prelude::RestoreSessionInfo {
            restore_orders: vec![
                mostro_core::prelude::RestoredOrdersInfo {
                    order_id: oid_zero,
                    trade_index: 0,
                    status: "active".to_string(),
                    counterparty_trade_pubkey: None,
                },
                mostro_core::prelude::RestoredOrdersInfo {
                    order_id: oid_valid,
                    trade_index: 2,
                    status: "active".to_string(),
                    counterparty_trade_pubkey: None,
                },
            ],
            restore_disputes: vec![],
        };
        let stage2 = vec![mostro_core::prelude::SmallOrder {
            id: Some(oid_valid),
            kind: Some(mostro_core::order::Kind::Sell),
            status: Some(mostro_core::order::Status::Active),
            amount: 50_000,
            fiat_code: "USD".to_string(),
            fiat_amount: 50,
            cashu_mint_url: Some("http://127.0.0.1:3338".to_string()),
            ..Default::default()
        }];

        let count = commit_restored_session(&target, &mk, &payload, &stage2, None, None);
        assert_eq!(count, 1, "trade_index == 0 order must be skipped");
        assert!(trade_store::find_by_order_id(&oid_zero.to_string()).is_none());
        let restored = trade_store::find_by_order_id(&oid_valid.to_string()).unwrap();
        assert_eq!(restored.trade_index, Some(2));
        assert_eq!(
            restored.cashu_mint_url, None,
            "loopback cashu_mint_url from SmallOrder must be rejected"
        );

        trade_store::clear_memory();
        keys::clear_memory();
    }
}
