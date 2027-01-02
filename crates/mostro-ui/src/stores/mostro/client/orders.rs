use nostrblue_protocol::CompactSortExt;
use super::*;
use crate::stores::nostr_client;
use dioxus::prelude::ReadableExt;
use mostro_core::prelude::*;
use nostr::prelude::*;
use nostr_sdk::prelude::Kind as NostrKind;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};

/// Grace window (seconds) during which a maker's pre-rotation trade pubkey
/// remains subscribed and backfilled after a confirmed `Action::TradePubkey`
/// rotation, so an in-flight take that read the pre-rotation key before the
/// daemon CAS committed can still deliver `PayInvoice`/`AddInvoice` DMs.
pub const PRE_ROTATION_WATCH_GRACE_SECS: u64 = 120;

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecentPreRotationRoute {
    order_id: String,
    pre_rotation_pubkey_hex: String,
    pre_rotation_index: u32,
    privacy_mode: bool,
    last_request_id: Option<u64>,
    expires_at_secs: u64,
}

static RECENT_PRE_ROTATION_KEYS: LazyLock<Mutex<Vec<RecentPreRotationRoute>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

/// Register a maker's pre-rotation trade pubkey to keep watching briefly after
/// confirmed `Action::TradePubkey` rotation (covering in-flight takes).
pub fn register_recent_pre_rotation_key(
    order_id: &str,
    pre_rotation_pubkey_hex: &str,
    pre_rotation_index: u32,
    privacy_mode: bool,
    last_request_id: Option<u64>,
) {
    register_recent_pre_rotation_key_at(
        order_id,
        pre_rotation_pubkey_hex,
        pre_rotation_index,
        privacy_mode,
        last_request_id,
        crate::platform::timestamp::now_secs(),
    );
}

fn register_recent_pre_rotation_key_at(
    order_id: &str,
    pre_rotation_pubkey_hex: &str,
    pre_rotation_index: u32,
    privacy_mode: bool,
    last_request_id: Option<u64>,
    now_secs: u64,
) {
    let oid = order_id.trim();
    let pk = pre_rotation_pubkey_hex.trim().to_ascii_lowercase();
    if oid.is_empty() || pk.is_empty() {
        return;
    }
    let expires_at_secs = now_secs.saturating_add(PRE_ROTATION_WATCH_GRACE_SECS);
    let mut list = RECENT_PRE_ROTATION_KEYS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    list.retain(|entry| entry.expires_at_secs > now_secs);
    if let Some(existing) = list
        .iter_mut()
        .find(|e| e.order_id == oid && e.pre_rotation_pubkey_hex == pk)
    {
        existing.pre_rotation_index = pre_rotation_index;
        existing.privacy_mode = privacy_mode;
        existing.last_request_id = last_request_id;
        existing.expires_at_secs = existing.expires_at_secs.max(expires_at_secs);
    } else {
        list.push(RecentPreRotationRoute {
            order_id: oid.to_string(),
            pre_rotation_pubkey_hex: pk,
            pre_rotation_index,
            privacy_mode,
            last_request_id,
            expires_at_secs,
        });
    }
}

pub(super) fn active_pre_rotation_routes_for_order_at(
    order_id: &str,
    now_secs: u64,
) -> Vec<(PublicKey, TradeRouteEntry)> {
    let mut list = RECENT_PRE_ROTATION_KEYS
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    list.retain(|entry| entry.expires_at_secs > now_secs);
    list.iter()
        .filter(|entry| entry.order_id == order_id)
        .filter_map(|entry| {
            let pk = PublicKey::from_hex(&entry.pre_rotation_pubkey_hex).ok()?;
            Some((
                pk,
                TradeRouteEntry {
                    trade_index: entry.pre_rotation_index,
                    order_id: entry.order_id.clone(),
                    privacy_mode: entry.privacy_mode,
                    last_request_id: entry.last_request_id,
                },
            ))
        })
        .collect()
}

/// Clear all tracked pre-rotation watch entries (logout, account switch, epoch switch).
pub fn clear_recent_pre_rotation_keys() {
    RECENT_PRE_ROTATION_KEYS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Clock-skew slack (seconds) for live/RPC `.since(...)` filters.
///
/// Replaces `.limit(0)` because `nostr-sdk 0.45` with
/// `verify_subscriptions(true)` drops any single-filter event arriving
/// before EOSE when `limit == Some(0)`. Existing `dedup` / `request_id` /
/// NIP-01 revision guards cleanly ignore overlap inside this short window.
pub const LIVE_FILTER_SKEW_SECS: u64 = 15;

/// Timestamp for live & RPC subscriptions (`now - LIVE_FILTER_SKEW_SECS`).
pub fn live_since_timestamp() -> nostr::types::time::Timestamp {
    let now = crate::platform::timestamp::now_secs();
    nostr::types::time::Timestamp::from(now.saturating_sub(LIVE_FILTER_SKEW_SECS))
}

/// Pure transport-aware builder for the live DM subscription filter.
///
/// - v2 (NIP-44 direct): `kinds=[14]`, `authors=[daemon]`, `#p=trade_pubkeys`,
///   `since=live_since_timestamp()`. Uses `.since(...)` instead of `.limit(0)`
///   so `nostr-sdk 0.45`'s pre-EOSE subscription verifier never drops fast
///   daemon replies.
/// - Returns `None` when `daemon_pubkey` is absent (protocol v1 GiftWrap was
///   removed and un-pinned kind-14 would collide with NIP-17 peer chat).
pub(super) fn dm_live_filter(
    transport: Transport,
    daemon_pubkey: Option<PublicKey>,
    trade_pubkeys: &[PublicKey],
) -> Option<Filter> {
    match transport {
        Transport::Nip44Direct => daemon_pubkey.map(|daemon| {
            Filter::new()
                .kind(NostrKind::PrivateDirectMessage)
                .author(daemon)
                .pubkeys(trade_pubkeys.iter().copied())
                .since(live_since_timestamp())
        }),
    }
}

/// Max stored events fetched per one-shot backfill request.
pub(super) const BACKFILL_LIMIT: usize = 200;

/// Pure transport-aware builder for the batch backfill filter.
///
/// Builds a fresh filter with `.since(last_sync - 3d)` and a positive
/// `.limit(BACKFILL_LIMIT)` so NIP-01 relays return historical events missed
/// while offline. Returns `None` if `daemon_pubkey` is missing.
pub(super) fn dm_backfill_filter(
    transport: Transport,
    daemon_pubkey: Option<PublicKey>,
    trade_pubkeys: &[PublicKey],
    last_sync_secs: i64,
) -> Option<Filter> {
    let since_secs = last_sync_secs.saturating_sub(BACKFILL_SLACK_SECS).max(0);
    let since = nostr::types::time::Timestamp::from(since_secs as u64);
    match transport {
        Transport::Nip44Direct => daemon_pubkey.map(|daemon| {
            Filter::new()
                .kind(NostrKind::PrivateDirectMessage)
                .author(daemon)
                .pubkeys(trade_pubkeys.iter().copied())
                .since(since)
                .limit(BACKFILL_LIMIT)
        }),
    }
}

/// Build a filter that subscribes to all Mostro DMs addressed to any of the
/// given active trade pubkeys for an explicit daemon pubkey.
pub fn active_trade_filter_for_daemon(
    daemon_pubkey: PublicKey,
    trade_pubkeys: &[PublicKey],
) -> Filter {
    Filter::new()
        .kind(NostrKind::PrivateDirectMessage)
        .author(daemon_pubkey)
        .pubkeys(trade_pubkeys.iter().copied())
        .since(live_since_timestamp())
}

/// Build a filter that subscribes to all Mostro DMs addressed to any of the
/// given active trade pubkeys on the currently configured daemon.
pub fn active_trade_filter(trade_pubkeys: &[PublicKey]) -> Filter {
    let (transport, daemon_pk) = current_transport_and_daemon();
    dm_live_filter(transport, daemon_pk, trade_pubkeys).unwrap_or_else(|| {
        Filter::new()
            .kind(NostrKind::PrivateDirectMessage)
            .pubkeys(trade_pubkeys.iter().copied())
            .since(live_since_timestamp())
    })
}

/// Build a bounded filter for kind 38386 dispute events from a daemon.
///
/// Bounded with a 30-day lookback and explicit limit so large relays never
/// flood the client with unbounded historical dispute archives.
pub fn dispute_status_filter(daemon_pubkey: PublicKey) -> Filter {
    let since = nostr::types::time::Timestamp::from(
        crate::platform::timestamp::now_secs().saturating_sub(30 * 86_400),
    );
    Filter::new()
        .kind(NostrKind::Custom(
            super::super::dispute_store::DISPUTE_EVENT_KIND,
        ))
        .author(daemon_pubkey)
        .since(since)
        .limit(200)
}

/// Local-storage key prefix for the high-water mark of the backfill cursor,
/// scoped by `(account_pk, daemon_pk)`.
const LAST_TRADE_BACKFILL_KEY: &str = "mostro_last_trade_backfill_secs";

/// 3-day slack window for the backfill `since` cursor.
pub(super) const BACKFILL_SLACK_SECS: i64 = 3 * 86_400;

/// Pool-safe targeted fetch helper for Mostro daemon relays.
///
/// Fails closed (never falls back to `FetchTarget::Auto` public social relays)
/// and verifies that at least one target daemon relay is connected before
/// returning `Ok`, so callers like `backfill_active_trades` never advance
/// cursors after an offline outage with zero reachable relays.
pub async fn fetch_from_daemon_relays(
    relays: &[String],
    filters: Vec<Filter>,
    profile: nostr_client::FetchProfile,
) -> Result<Vec<Event>, String> {
    if filters.is_empty() {
        return Ok(Vec::new());
    }
    let client = nostr_client::get_client().ok_or_else(|| "Client not initialized".to_string())?;
    let connected =
        crate::stores::relay::specialty::ensure_p2p_relays_connected_for(&client, relays).await;
    let parsed_urls: Vec<nostr::types::RelayUrl> = connected
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .collect();
    if parsed_urls.is_empty() {
        return Err("No reachable daemon relays configured".to_string());
    }
    // Wait briefly for at least one daemon relay WebSocket connection so
    // offline fetches fail instead of returning empty `Ok(vec![])`.
    let deadline = universal_time::Instant::now() + std::time::Duration::from_secs(3);
    let mut any_connected = false;
    loop {
        for url in &parsed_urls {
            if let Ok(Some(relay)) = client.relay(url.clone()).await
                && relay.status() == nostr_sdk::prelude::RelayStatus::Connected
            {
                any_connected = true;
                break;
            }
        }
        if any_connected || universal_time::Instant::now() >= deadline {
            break;
        }
        crate::platform::timer::sleep_ms(50).await;
    }
    if !any_connected {
        return Err("No daemon relays connected".to_string());
    }
    let targets: Vec<(nostr::types::RelayUrl, Vec<Filter>)> = parsed_urls
        .into_iter()
        .map(|u| (u, filters.clone()))
        .collect();
    nostr_client::fetch_with_client(&client, nostr_client::FetchTarget::Targeted(targets), profile)
        .await
        .map(|events| events.into_iter().collect())
        .map_err(|e| e.to_string())
}

/// Build a one-shot backfill filter covering Mostro DMs addressed to any of
/// the given trade pubkeys since `last_sync - 3 days`, on the current
/// daemon's transport.
#[allow(dead_code)]
pub fn backfill_filter(
    trade_pubkeys: &[PublicKey],
    last_sync_secs: i64,
) -> Option<Filter> {
    let (transport, daemon_pk) = current_transport_and_daemon();
    dm_backfill_filter(transport, daemon_pk, trade_pubkeys, last_sync_secs)
}

fn backfill_cursor_key(account_pk: Option<&str>, daemon_hex: &str) -> String {
    let acct = account_pk
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "anon".to_string());
    let dpk = daemon_hex.trim().to_ascii_lowercase();
    format!("{LAST_TRADE_BACKFILL_KEY}_{acct}_{dpk}")
}

fn register_backfill_cursor_key(account_pk: Option<&str>, key: &str) {
    let idx_key =
        nostrblue_core::lifecycle::mostro_storage_keys::backfill_cursor_index_key(account_pk);
    let mut keys: Vec<String> = crate::platform::storage::get::<String>(&idx_key)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if !keys.iter().any(|existing| existing == key) {
        keys.push(key.to_string());
        if let Ok(json) = serde_json::to_string(&keys) {
            let _ = crate::platform::storage::set(&idx_key, &json);
        }
    }
}

/// Delete all indexed backfill cursors for `account_pk` (used on logout,
/// account purge, session wipe, and identity phrase replacement).
pub fn clear_backfill_cursors_for_account(account_pk: Option<&str>) {
    let idx_key =
        nostrblue_core::lifecycle::mostro_storage_keys::backfill_cursor_index_key(account_pk);
    if let Ok(json) = crate::platform::storage::get::<String>(&idx_key)
        && let Ok(keys) = serde_json::from_str::<Vec<String>>(&json)
    {
        for k in keys {
            let _ = crate::platform::storage::delete(&k);
        }
    }
    let _ = crate::platform::storage::delete(&idx_key);
}

/// Read the persisted `(account, daemon)`-scoped backfill cursor.
pub(super) fn read_backfill_cursor_for(account_pk: Option<&str>, daemon_hex: &str) -> i64 {
    let key = backfill_cursor_key(account_pk, daemon_hex);
    crate::platform::storage::get::<i64>(&key).unwrap_or(0)
}

/// Persist the `(account, daemon)`-scoped backfill cursor and register it in
/// the account's cursor index so logout/reset sweeps it cleanly.
pub(super) fn write_backfill_cursor_for(account_pk: Option<&str>, daemon_hex: &str, secs: i64) {
    let key = backfill_cursor_key(account_pk, daemon_hex);
    register_backfill_cursor_key(account_pk, &key);
    let _ = crate::platform::storage::set(&key, &secs);
}

/// Prevents overlapping `backfill_active_trades` invocations. The login
/// monitor (`start_background_trade_monitor`) and the toast-drainer periodic
/// poll (`mostro_toast_drainer`) can fire concurrently; without this guard
/// both would issue duplicate `fetch_events` round-trips for the same window.
static IS_BACKFILLING: AtomicBool = AtomicBool::new(false);

/// RAII guard that releases the backfill flag on drop — covering every return
/// path and panics — so `IS_BACKFILLING` can never get stuck set.
struct BackfillGuard;
impl Drop for BackfillGuard {
    fn drop(&mut self) {
        IS_BACKFILLING.store(false, Ordering::SeqCst);
    }
}

/// Phase 1.6 (M5) one-shot backfill: fetch gift wraps for all active trades
/// covering the window `[last_sync - 3 days, now]` and process them through
/// the same `apply_mostro_action` path used by the live subscription.
///
/// This catches events that arrived while the app was closed or the
/// subscription was unmounted. Without this, the user would miss trade
/// updates that happened between sessions.
/// One active trade routed by a recipient trade pubkey.
///
/// Multiple entries may share the same pubkey in full privacy mode (where
/// every trade uses `identity_keys`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TradeRouteEntry {
    pub trade_index: u32,
    pub order_id: String,
    pub privacy_mode: bool,
    pub last_request_id: Option<u64>,
}

/// Resolve which trade candidate an incoming Mostro message belongs to.
///
/// - In normal mode (`candidates.len() == 1`), returns the unique match immediately.
/// - In privacy mode (multiple active trades share `identity_keys`), matches by
///   `msg_order_id` first, then `msg_request_id` (for placeholder → UUID
///   migration), and falls back to the unique candidate only if unambiguous.
pub fn select_matching_trade(
    candidates: &[TradeRouteEntry],
    msg_order_id: Option<uuid::Uuid>,
    msg_request_id: Option<u64>,
) -> Option<&TradeRouteEntry> {
    if candidates.is_empty() {
        return None;
    }
    if let Some(oid) = msg_order_id {
        let oid_str = oid.to_string();
        if let Some(exact) = candidates.iter().find(|c| c.order_id == oid_str) {
            return Some(exact);
        }
    }
    if let Some(rid) = msg_request_id
        && let Some(by_req) = candidates.iter().find(|c| c.last_request_id == Some(rid))
    {
        return Some(by_req);
    }
    if candidates.len() == 1 {
        return Some(&candidates[0]);
    }
    // Multiple privacy-mode trades and neither order_id nor request_id matched:
    // check if exactly one placeholder is waiting for a NewOrder ACK.
    let placeholders: Vec<&TradeRouteEntry> = candidates
        .iter()
        .filter(|c| {
            c.order_id.starts_with("maker-")
                || c.order_id.starts_with("taker-")
                || c.order_id.starts_with("range-child-pending-")
        })
        .collect();
    if placeholders.len() == 1 {
        return Some(placeholders[0]);
    }
    None
}

/// Multi-daemon routing map keyed by `(daemon_pubkey, recipient_trade_pubkey)`
/// across EVERY monitored trade on EVERY daemon.
pub fn build_trade_route_map_all_daemons() -> HashMap<(PublicKey, PublicKey), Vec<TradeRouteEntry>>
{
    let keys = match super::super::keys::try_get() {
        Some(k) => k,
        None => return HashMap::new(),
    };
    let mut map: HashMap<(PublicKey, PublicKey), Vec<TradeRouteEntry>> = HashMap::new();
    for trade in super::super::trade_store::monitored_trades_all_daemons() {
        let Ok(resolved) = super::super::node_config::resolve_daemon_for_trade(&trade) else {
            continue;
        };
        let daemon_pk = resolved.pubkey;
        let pk_opt = trade
            .my_trade_pubkey
            .as_deref()
            .and_then(|hex| PublicKey::from_hex(hex).ok())
            .or_else(|| {
                keys.get_trade_key_for_trade(trade.trade_index, trade.privacy_mode)
                    .ok()
                    .map(|k| k.public_key())
            });
        if let Some(pk) = pk_opt {
            map.entry((daemon_pk, pk)).or_default().push(TradeRouteEntry {
                trade_index: trade.trade_index.unwrap_or(0),
                order_id: trade.order_id.clone(),
                privacy_mode: trade.privacy_mode,
                last_request_id: trade.last_request_id,
            });
        }
        if let (Some(rot_pk_hex), Some(rot_idx)) = (
            trade.pending_rotation_pubkey.as_deref(),
            trade.pending_rotation_index,
        ) && let Ok(rot_pk) = PublicKey::from_hex(rot_pk_hex)
        {
            map.entry((daemon_pk, rot_pk))
                .or_default()
                .push(TradeRouteEntry {
                    trade_index: rot_idx,
                    order_id: trade.order_id.clone(),
                    privacy_mode: trade.privacy_mode,
                    last_request_id: trade.last_request_id,
                });
        }
        let now_secs = crate::platform::timestamp::now_secs();
        for (pre_pk, pre_entry) in active_pre_rotation_routes_for_order_at(&trade.order_id, now_secs)
        {
            if pk_opt != Some(pre_pk) {
                let entries = map.entry((daemon_pk, pre_pk)).or_default();
                if !entries.iter().any(|e| e.order_id == pre_entry.order_id) {
                    entries.push(pre_entry);
                }
            }
        }
    }
    map
}

pub async fn backfill_active_trades() {
    backfill_active_trades_with_force(false).await;
}

/// Backfill missed Mostro daemon DMs across all monitored daemons.
///
/// When `force_lookback` is `true` (used by Stage 4 post-restore hydrate),
/// bypasses any previously persisted backfill cursor so newly restored trades
/// immediately recover hold invoices, bond claims, payout proofs, and status
/// updates from the last 72 hours.
pub async fn backfill_active_trades_with_force(force_lookback: bool) {
    if IS_BACKFILLING.swap(true, Ordering::SeqCst) {
        log::debug!("backfill_active_trades already in progress; skipping");
        return;
    }
    let _guard = BackfillGuard;

    let session = crate::stores::auth_store::session_generation();
    let account_pk = crate::stores::auth_store::get_pubkey();
    let Some(keys) = super::super::keys::try_get() else {
        return;
    };

    // Group monitored trades across ALL daemons by hosting daemon pubkey so
    // non-active daemon trades also recover missed DMs on reconnect/relaunch.
    struct DaemonBatch {
        daemon_pk: PublicKey,
        daemon_hex: String,
        relays: Vec<String>,
        routes: HashMap<PublicKey, Vec<TradeRouteEntry>>,
    }
    let mut by_daemon: HashMap<PublicKey, DaemonBatch> = HashMap::new();
    for trade in super::super::trade_store::monitored_trades_all_daemons() {
        let Ok(resolved) = super::super::node_config::resolve_daemon_for_trade(&trade) else {
            continue;
        };
        let batch = by_daemon
            .entry(resolved.pubkey)
            .or_insert_with(|| DaemonBatch {
                daemon_pk: resolved.pubkey,
                daemon_hex: resolved.pubkey_hex.clone(),
                relays: resolved.config.relays.clone(),
                routes: HashMap::new(),
            });
        for r in &resolved.config.relays {
            if !batch.relays.iter().any(|existing| existing == r) {
                batch.relays.push(r.clone());
            }
        }
        let pk_opt = trade
            .my_trade_pubkey
            .as_deref()
            .and_then(|hex| PublicKey::from_hex(hex).ok())
            .or_else(|| {
                keys.get_trade_key_for_trade(trade.trade_index, trade.privacy_mode)
                    .ok()
                    .map(|k| k.public_key())
            });
        if let Some(pk) = pk_opt {
            batch.routes.entry(pk).or_default().push(TradeRouteEntry {
                trade_index: trade.trade_index.unwrap_or(0),
                order_id: trade.order_id.clone(),
                privacy_mode: trade.privacy_mode,
                last_request_id: trade.last_request_id,
            });
        }
        if let (Some(rot_pk_hex), Some(rot_idx)) = (
            trade.pending_rotation_pubkey.as_deref(),
            trade.pending_rotation_index,
        ) && let Ok(rot_pk) = PublicKey::from_hex(rot_pk_hex)
        {
            batch
                .routes
                .entry(rot_pk)
                .or_default()
                .push(TradeRouteEntry {
                    trade_index: rot_idx,
                    order_id: trade.order_id.clone(),
                    privacy_mode: trade.privacy_mode,
                    last_request_id: trade.last_request_id,
                });
        }
        let now_secs = crate::platform::timestamp::now_secs();
        for (pre_pk, pre_entry) in active_pre_rotation_routes_for_order_at(&trade.order_id, now_secs)
        {
            if pk_opt != Some(pre_pk) {
                let entries = batch.routes.entry(pre_pk).or_default();
                if !entries.iter().any(|e| e.order_id == pre_entry.order_id) {
                    entries.push(pre_entry);
                }
            }
        }
    }

    if by_daemon.is_empty() {
        return;
    }

    let mut applied = 0usize;
    for mut batch in by_daemon.into_values() {
        if !crate::stores::auth_store::session_current(session) {
            return;
        }
        let all_pks: Vec<PublicKey> = batch.routes.keys().copied().collect();
        if all_pks.is_empty() {
            continue;
        }
        let last_sync = if force_lookback {
            0
        } else {
            read_backfill_cursor_for(account_pk.as_deref(), &batch.daemon_hex)
        };
        let filters: Vec<Filter> = all_pks
            .chunks(50)
            .filter_map(|chunk| {
                dm_backfill_filter(
                    Transport::Nip44Direct,
                    Some(batch.daemon_pk),
                    chunk,
                    last_sync,
                )
            })
            .collect();

        let events = match fetch_from_daemon_relays(
            &batch.relays,
            filters,
            nostr_client::FetchProfile::Slow,
        )
        .await
        {
            Ok(events) => events,
            Err(e) => {
                log::debug!(
                    "backfill fetch failed for daemon {} (non-fatal): {e}",
                    batch.daemon_hex
                );
                continue;
            }
        };
        if !crate::stores::auth_store::session_current(session) {
            return;
        }

        let now_secs = crate::platform::timestamp::now_secs() as i64;
        let mut ordered_events: Vec<Event> = events;
        ordered_events.sort_compact_by_key(|e| (e.created_at, e.id));

        for event in ordered_events {
            if !crate::stores::auth_store::session_current(session) {
                return;
            }
            if super::super::dedup::is_seen(&event.id) {
                continue;
            }

            let recipient = match event.tags.public_keys().next() {
                Some(pk) => pk,
                None => continue,
            };
            let candidates = match batch.routes.get(&recipient) {
                Some(entries) => entries.clone(),
                None => continue,
            };
            let keys = match super::super::keys::try_get() {
                Some(k) => k,
                None => continue,
            };
            let first = &candidates[0];
            let tk = match keys.get_trade_key_for_trade(
                if first.trade_index > 0 {
                    Some(first.trade_index)
                } else {
                    None
                },
                first.privacy_mode,
            ) {
                Ok(k) => k,
                Err(_) => continue,
            };

            let unwrapped = match unwrap_mostro_response_from(&event, &tk, &batch.daemon_pk).await {
                Ok(Some(u)) => u,
                Ok(None) => continue,
                Err(_) => continue,
            };
            let inner = unwrapped.message.get_inner_message_kind();
            let action = unwrapped
                .message
                .inner_action()
                .unwrap_or(mostro_core::prelude::Action::CantDo);
            if matches!(
                action,
                mostro_core::prelude::Action::RestoreSession
                    | mostro_core::prelude::Action::LastTradeIndex
                    | mostro_core::prelude::Action::Orders
                    | mostro_core::prelude::Action::UserInfo
            ) {
                continue;
            }
            let Some(matched) = select_matching_trade(&candidates, inner.id, inner.request_id)
            else {
                log::debug!(
                    "backfill: could not disambiguate event {} among {} trades sharing pubkey {}",
                    event.id,
                    candidates.len(),
                    recipient
                );
                continue;
            };
            let order_id = matched.order_id.clone();
            let payload = inner.payload.clone();
            let msg_request_id = inner.request_id;
            let my_pk_hex = tk.public_key().to_hex();

            let mut trade = match super::super::trade_store::find_by_order_id(&order_id) {
                Some(t) => t,
                None => {
                    // Fallback: if a previous event in this batch migrated the
                    // placeholder to a UUID, resolve directly via `inner.id`.
                    match inner
                        .id
                        .and_then(|uuid| super::super::trade_store::find_by_order_id(&uuid.to_string()))
                    {
                        Some(t) => t,
                        None => continue,
                    }
                }
            };
            // Mark seen ONLY after routing and trade lookup succeeded so
            // restore-channel or temporarily ambiguous events are never poisoned.
            super::super::dedup::mark_seen(event.id);

            let trade_before = trade.clone();
            let original_order_id = trade.order_id.clone();
            let old_status = trade.status;
            // Link range-child `Action::NewOrder` BEFORE `apply_mostro_action_from`
            // migrates `trade.order_id`, mirroring `use_mostro_session` (`H19`).
            if action == mostro_core::prelude::Action::NewOrder
                && let Some(mostro_core::prelude::Payload::Order(ref ord)) = payload
                && let Some(real_id) = ord.id
            {
                let persisted_bind = trade
                    .trade_index
                    .and_then(super::super::trade_store::take_pending_next_trade_by_index);
                if let Some(ref entry) = persisted_bind {
                    if trade.parent_order_id.is_none() {
                        trade.parent_order_id = Some(entry.parent_order_id.clone());
                    }
                    trade.privacy_mode = entry.parent_privacy_mode;
                }
                if original_order_id.starts_with("range-child-pending-")
                    || persisted_bind.is_some()
                {
                    let real_id_str = real_id.to_string();
                    if let Some(ref parent_id) = trade.parent_order_id
                        && let Some(mut parent) = super::super::trade_store::find_by_order_id(parent_id)
                    {
                        parent.child_order_id = Some(real_id_str);
                        super::super::trade_store::upsert(parent);
                    }
                }
            }
            let action_for_status = action.clone();
            let (new_status, toasts) = apply_mostro_action_from(
                &mut trade,
                action,
                &payload,
                unwrapped.sender,
                &batch.daemon_pk,
                &my_pk_hex,
            );
            for t in toasts {
                let body = t.body.unwrap_or_default();
                super::super::enqueue_background_toast(t.title, body);
            }
            // Handle late creation/take rejection `CantDo` in backfill symmetrically
            // with `use_mostro_session` so failed placeholders don't linger.
            if action_for_status == mostro_core::prelude::Action::CantDo
                && let Some(mostro_core::prelude::Payload::CantDo(Some(reason))) = &payload
            {
                let is_creation_or_take_reject = is_creation_or_take_reject_reason(reason);
                let is_unconfirmed_taker_pending =
                    trade.role == super::super::trade_store::TradeRole::Taker
                        && trade.status == super::super::trade_store::TradeStatus::Pending
                        && !super::super::creation_ledger::entries_for_order(&original_order_id)
                            .iter()
                            .any(|e| e.confirmed);
                if is_creation_or_take_reject
                    && (trade.is_placeholder() || is_unconfirmed_taker_pending)
                {
                    super::super::trade_store::remove(&original_order_id);
                    super::super::creation_ledger::remove_by_order_id(&original_order_id);
                    applied += 1;
                    let _ = super::super::waiter::try_satisfy_waiter(
                        &original_order_id,
                        msg_request_id,
                        unwrapped.message,
                    );
                    continue;
                }
            }
            if let Some(ns) = new_status {
                trade = super::super::trade_store::apply_status_for_action(
                    &trade,
                    ns,
                    &action_for_status,
                );
            }
            if trade.status != old_status || trade != trade_before {
                log::info!(
                    "backfill: trade {} status {:?} → {:?}",
                    trade.order_id,
                    old_status,
                    trade.status
                );
                let migrated_from_placeholder = original_order_id != trade.order_id
                    && (original_order_id.starts_with("maker-")
                        || original_order_id.starts_with("taker-")
                        || original_order_id.starts_with("range-child-pending-"));
                if migrated_from_placeholder {
                    super::super::trade_store::remove(&original_order_id);
                    super::super::creation_ledger::remove_by_order_id(&original_order_id);
                    // Update in-batch route entries so subsequent events in the
                    // same backfill batch find the migrated UUID immediately.
                    for entries in batch.routes.values_mut() {
                        for entry in entries.iter_mut() {
                            if entry.order_id == original_order_id {
                                entry.order_id = trade.order_id.clone();
                            }
                        }
                    }
                }
                if (migrated_from_placeholder
                    || (action_for_status != mostro_core::prelude::Action::CantDo
                        && old_status == super::super::trade_store::TradeStatus::Pending))
                    && uuid::Uuid::parse_str(&trade.order_id).is_ok()
                {
                    super::super::creation_ledger::append(
                        super::super::creation_ledger::CreationLedgerEntry {
                            order_id: trade.order_id.clone(),
                            role: trade.role,
                            kind: trade.kind.clone(),
                            trade_index: trade.trade_index,
                            privacy_mode: trade.privacy_mode,
                            my_trade_pubkey: trade.my_trade_pubkey.clone(),
                            daemon_pubkey: trade.daemon_pubkey.clone(),
                            created_at: trade.created_at,
                            confirmed: true,
                        },
                    );
                }
                super::super::trade_store::upsert(trade.clone());
                applied += 1;
                if trade.status.is_terminal() {
                    super::super::waiter::prune_waiters_for_order(&trade.order_id);
                }
            }
            // Wake any in-flight UI action waiter so a background backfill tick
            // racing a TradeDetail action never leaves the UI waiting until timeout.
            if !super::super::waiter::try_satisfy_waiter(
                &trade.order_id,
                msg_request_id,
                unwrapped.message.clone(),
            ) && original_order_id != trade.order_id
            {
                let _ = super::super::waiter::try_satisfy_waiter(
                    &original_order_id,
                    msg_request_id,
                    unwrapped.message,
                );
            }
        }

        write_backfill_cursor_for(account_pk.as_deref(), &batch.daemon_hex, now_secs);
    }

    if applied > 0 && crate::stores::auth_store::session_current(session) {
        let _ = super::super::trade_store::publish().await;
    }
    log::info!("backfill complete: {} trade(s) updated", applied);
}

/// Stage 4 post-restore chat hydrate: fetch recent encrypted peer & solver
/// chat frames (last 7 days) for monitored trades hosted on `daemon_pubkey_hex`
/// and persist them into `chat_log` so restored trades display existing
/// conversation history immediately without requiring a reload.
pub async fn backfill_trade_chats_for_daemon(
    daemon_pubkey_hex: &str,
    daemon_relays: &[String],
) {
    if daemon_relays.is_empty() {
        return;
    }
    let session = crate::stores::auth_store::session_generation();
    let Some(keys) = super::super::keys::try_get() else {
        return;
    };
    struct BackfillChatRoute {
        shared: mostro_core::chat::SharedKey,
        sign_pk: PublicKey,
        allowed: Vec<PublicKey>,
        my_pk: PublicKey,
        order_id: String,
        dispute_id: Option<String>,
        is_solver: bool,
    }
    let mut routes: Vec<BackfillChatRoute> = Vec::new();
    for trade in super::super::trade_store::monitored_trades_all_daemons() {
        if !trade.daemon_pubkey.is_empty()
            && !trade.daemon_pubkey.eq_ignore_ascii_case(daemon_pubkey_hex)
        {
            continue;
        }
        let Ok(tk) = keys.get_trade_key_for_trade(trade.trade_index, trade.privacy_mode) else {
            continue;
        };
        let my_pk = tk.public_key();
        if let Some(peer_hex) = trade.counterparty_pubkey.as_deref()
            && let Ok(peer_pk) = PublicKey::parse(peer_hex)
            && let Ok(shared) = mostro_core::chat::SharedKey::derive(tk.secret_key(), &peer_pk)
            && let Ok((_, sign)) = shared.chat_keys()
        {
            routes.push(BackfillChatRoute {
                shared,
                sign_pk: sign.public_key(),
                allowed: vec![my_pk, peer_pk],
                my_pk,
                order_id: trade.order_id.clone(),
                dispute_id: None,
                is_solver: false,
            });
        }
        if let Some(solver_hex) = trade.solver_pubkey.as_deref()
            && let Ok(solver_pk) = PublicKey::parse(solver_hex)
            && let Ok(shared) = mostro_core::chat::SharedKey::derive(tk.secret_key(), &solver_pk)
            && let Ok((_, sign)) = shared.chat_keys()
        {
            routes.push(BackfillChatRoute {
                shared,
                sign_pk: sign.public_key(),
                allowed: vec![my_pk, solver_pk],
                my_pk,
                order_id: trade.order_id.clone(),
                dispute_id: trade.dispute_id.clone(),
                is_solver: true,
            });
        }
    }
    if routes.is_empty() {
        return;
    }

    let since_ts = Timestamp::from(
        crate::platform::timestamp::now_secs().saturating_sub(7 * 86_400),
    );
    let mut sign_pks: Vec<PublicKey> = routes.iter().map(|r| r.sign_pk).collect();
    sign_pks.sort();
    sign_pks.dedup();

    let filters: Vec<Filter> = sign_pks
        .chunks(50)
        .map(|chunk| {
            Filter::new()
                .kind(nostr::event::Kind::PrivateDirectMessage)
                .authors(chunk.iter().copied())
                .since(since_ts)
                .limit(200)
        })
        .collect();

    let events = match fetch_from_daemon_relays(
        daemon_relays,
        filters,
        nostr_client::FetchProfile::Slow,
    )
    .await
    {
        Ok(evs) => evs,
        Err(e) => {
            log::debug!("post-restore chat backfill skipped ({e})");
            return;
        }
    };
    if !crate::stores::auth_store::session_current(session) {
        return;
    }

    let now_secs = crate::platform::timestamp::now_secs();
    let mut hydrated_msgs = 0usize;
    for event in events {
        for route in &routes {
            if event.pubkey != route.sign_pk {
                continue;
            }
            let Ok(decoded) = super::super::chat::decode_chat_event_at(
                &route.shared,
                &route.sign_pk,
                &route.allowed,
                &event,
                now_secs,
            )
            .await
            else {
                continue;
            };
            let is_me = decoded.sender == route.my_pk;
            let (content, attachments) =
                super::super::chat_log::decode_chat_content(&decoded.content);
            let history = if route.is_solver {
                let effective_did = if let Some(did) = &route.dispute_id {
                    super::super::chat_log::migrate_dispute_fallback_key(&route.order_id, did);
                    Some(did.clone())
                } else {
                    Some(format!("order-{}", route.order_id))
                };
                super::super::chat_log::ChatHistory::Dispute(effective_did)
            } else {
                super::super::chat_log::ChatHistory::Trade(route.order_id.clone())
            };
            let mut existing = history.load();
            let msg = super::super::chat_log::ChatMsg {
                sender_hex: decoded.sender.to_hex(),
                content,
                timestamp: decoded.created_at.as_secs() as i64,
                is_me,
                attachments,
            };
            if !super::super::chat_log::ChatMsg::is_in(&existing, &msg) {
                existing.push(msg);
                existing.sort_compact_by_key(|m| m.timestamp);
                history.save(&existing);
                hydrated_msgs += 1;
            }
            break;
        }
    }
    if hydrated_msgs > 0 {
        log::info!(
            "Post-restore Stage 4 hydrated {hydrated_msgs} encrypted chat message(s) for daemon {daemon_pubkey_hex}"
        );
    }
}

/// Build a filter for live updates to a specific order (kind 38383, NIP-33).
/// Safe to use `.since(...)` here — order events are not anonymized.
#[cfg(test)]
pub fn order_live_filter(maker_pubkey: PublicKey, d_tag: &str) -> Filter {
    Filter::new()
        .kind(NostrKind::Custom(38383))
        .author(maker_pubkey)
        .identifier(d_tag)
        .since(live_since_timestamp())
}

/// Build a filter for kind 38385 (Mostro node info) discovery.
#[cfg(test)]
pub fn node_info_filter() -> Filter {
    Filter::new()
        .kind(NostrKind::Custom(38385))
        .custom_tag(SingleLetterTag::from_char('z').unwrap(), "info")
        .custom_tag(SingleLetterTag::from_char('y').unwrap(), "mostro")
        .since(live_since_timestamp())
}

/// Fetch and authenticate (`MOSTRO-075`) the daemon's latest kind-38385 info
/// event without mutating global config state (`M5`).
pub async fn fetch_daemon_info_event(
    node_pubkey: PublicKey,
    relays: &[String],
) -> Option<(u64, super::super::node_config::MostroNodeInfo, Event)> {
    let filter = Filter::new()
        .author(node_pubkey)
        .kind(NostrKind::Custom(38385))
        .identifier(node_pubkey.to_hex())
        .limit(5);
    let mut merged_relays: Vec<String> = relays.to_vec();
    for fallback in crate::stores::relay::specialty::resolve_p2p_relay_urls() {
        if !merged_relays.iter().any(|r| r == &fallback) {
            merged_relays.push(fallback);
        }
    }
    let events = fetch_from_daemon_relays(
        &merged_relays,
        vec![filter],
        nostr_client::FetchProfile::Slow,
    )
    .await
    .ok()?;
    let mut candidates: Vec<&Event> = events
        .iter()
        .filter(|e| e.pubkey == node_pubkey)
        .collect();
    candidates.sort_compact_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| a.id.cmp(&b.id)));
    for event in candidates {
        if let Some(info) = super::super::node_config::MostroNodeInfo::from_event(event) {
            return Some((event.created_at.as_secs(), info, event.clone()));
        }
    }
    None
}

/// Fetch, authenticate (`MOSTRO-075`), and apply the daemon's latest kind-38385
/// info event to `KNOWN_DAEMONS`, `MOSTRO_NODE_CONFIG`, and `MOSTRO_NODE_INFO`.
pub async fn fetch_and_apply_daemon_info(
    node_pubkey: PublicKey,
    relays: &[String],
) -> Option<super::super::node_config::MostroNodeInfo> {
    let (_ts, info, event) = fetch_daemon_info_event(node_pubkey, relays).await?;
    super::super::node_config::update_pow_from_event(&event);
    Some(info)
}

/// Fetch the daemon's current base PoW requirement from kind-38385 events
/// (hydrating all daemon capabilities in the process).
pub async fn fetch_daemon_pow(node_pubkey: PublicKey, relays: &[String]) -> Option<u8> {
    fetch_and_apply_daemon_info(node_pubkey, relays)
        .await
        .map(|info| info.pow)
}

/// Returns `true` when `reason` is a valid `mostro v0.20.5` refusal to an
/// unconfirmed `NewOrder`, `TakeBuy`, or `TakeSell` request, meaning any
/// unconfirmed local placeholder or pending taker row should be removed.
pub fn is_creation_or_take_reject_reason(reason: &CantDoReason) -> bool {
    matches!(
        reason,
        CantDoReason::PendingOrderExists
            | CantDoReason::NotFound
            | CantDoReason::InvalidAmount
            | CantDoReason::OutOfRangeSatsAmount
            | CantDoReason::OutOfRangeFiatAmount
            | CantDoReason::InvalidFiatCurrency
            | CantDoReason::InvalidInvoice
            | CantDoReason::InvalidPaymentRequest
            | CantDoReason::InvalidTradeIndex
            | CantDoReason::InvalidOrderKind
            | CantDoReason::InvalidOrderStatus
            | CantDoReason::InvalidPubkey
            | CantDoReason::InvalidSignature
            | CantDoReason::InvalidParameters
            | CantDoReason::InvalidPayload
            | CantDoReason::InvalidAction
            | CantDoReason::OrderAlreadyCanceled
            | CantDoReason::CantCreateUser
            | CantDoReason::NotAllowedByStatus
            | CantDoReason::NotAuthorized
            | CantDoReason::PriceTooStale
            | CantDoReason::MaintenanceMode
            | CantDoReason::TooManyRequests
            | CantDoReason::InvalidMintUrl
            | CantDoReason::CashuMintUnavailable
            | CantDoReason::Unknown
    )
}

/// Determine the effective PoW difficulty to use when sending a specific
/// [`Action`] to a Mostro daemon from an optional trade pubkey.
///
/// Always hydrates the full kind-38385 info event when `info_updated_at == 0`
/// or `MOSTRO_NODE_INFO` is unpopulated (never short-circuiting on `pow > 0`
/// while `pow_first_contact` or capabilities are still unknown), and upgrades
/// follow-up actions sent from recently rotated (`Action::TradePubkey`) or
/// range-child (`NextTrade`) pubkeys to `pow_first_contact` within the daemon's
/// `SpamGate` refresh window.
pub async fn resolve_effective_pow_for_action_from_sender(
    node: &super::super::node_config::MostroNodeConfig,
    node_pk: PublicKey,
    action: &Action,
    sender_trade_pubkey_hex: Option<&str>,
) -> u8 {
    let is_active_daemon = super::super::node_config::try_get()
        .is_some_and(|cfg| matches_pubkey(&cfg.pubkey, &node_pk));
    let needs_hydrate = node.info_updated_at == 0
        || (is_active_daemon
            && super::super::node_config::MOSTRO_NODE_INFO
                .try_read()
                .map(|g| g.is_none())
                .unwrap_or(true));
    if needs_hydrate {
        let _ = fetch_and_apply_daemon_info(node_pk, &node.relays).await;
    }
    if let Some(fresh_cfg) = super::super::node_config::try_get()
        && matches_pubkey(&fresh_cfg.pubkey, &node_pk)
    {
        return fresh_cfg.effective_pow_for_action_from_sender(action, sender_trade_pubkey_hex);
    }
    if dioxus::core::Runtime::try_current().is_some() {
        use crate::stores::entity_store::EntityStoreExt;
        let key = node_pk.to_hex().to_ascii_lowercase();
        if let Some(known) = super::super::node_config::KNOWN_DAEMONS
            .resolve()
            .peek_entry(&key)
        {
            return known.effective_pow_for_action_from_sender(action, sender_trade_pubkey_hex);
        }
    }
    node.effective_pow_for_action_from_sender(action, sender_trade_pubkey_hex)
}

/// Determine the effective PoW difficulty to use when sending a specific
/// [`Action`] to a Mostro daemon.
pub async fn resolve_effective_pow_for_action(
    node: &super::super::node_config::MostroNodeConfig,
    node_pk: PublicKey,
    action: &Action,
) -> u8 {
    resolve_effective_pow_for_action_from_sender(node, node_pk, action, None).await
}

/// Determine the effective PoW difficulty for first-contact/general outbound
/// actions (`Action::NewOrder` lane: `max(pow, pow_first_contact)`).
pub async fn resolve_effective_pow(
    node: &super::super::node_config::MostroNodeConfig,
    node_pk: PublicKey,
) -> u8 {
    resolve_effective_pow_for_action(node, node_pk, &Action::NewOrder).await
}

/// Add the configured Mostro daemon relays to the nostr-sdk client pool
/// and connect them using the specialty relay pattern (with relay options,
/// connection verification, and bounded concurrency).
///
/// Delegates to [`crate::stores::relay::specialty::ensure_p2p_relays_connected`].
/// Must be called before `subscribe_to` or `fetch_events_from` with
/// node relay URLs, since those methods require relays to already be in the pool.
pub async fn ensure_node_relays_connected() {
    let client = match nostr_client::get_client() {
        Some(c) => c,
        None => return,
    };
    crate::stores::relay::specialty::ensure_p2p_relays_connected(&client).await;
}

