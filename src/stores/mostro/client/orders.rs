use nostrblue_protocol::CompactSortExt;
use super::*;
use crate::stores::nostr_client;
use dioxus::prelude::ReadableExt;
use mostro_core::prelude::*;
use nostr::prelude::*;
use nostr_sdk::prelude::Kind as NostrKind;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

/// Pure transport-aware builder for the live DM subscription filter.
///
/// - v2 (NIP-44 direct): `kinds=[14]`, `authors=[daemon]`, `#p=trade_pubkeys`.
///   The authors pin is LOAD-BEARING: kind 14 is shared with NIP-17 peer chat,
///   so without it nostr.blue's own DM machinery would misparse Mostro replies
///   as peer chat. When no daemon pubkey is known yet, falls back to kind 1059
///   rather than emitting an un-pinned kind-14 filter.
pub(super) fn dm_live_filter(
    transport: Transport,
    daemon_pubkey: Option<PublicKey>,
    trade_pubkeys: &[PublicKey],
) -> Filter {
    match transport {
        Transport::Nip44Direct => {
            // The authors pin requires the daemon's pubkey. If it's missing
            // (config not yet loaded), fall back to gift-wrap shape rather
            // than emitting an un-pinned kind-14 filter that would collide
            // with NIP-17 chat.
            match daemon_pubkey {
                Some(daemon) => Filter::new()
                    .kind(NostrKind::PrivateDirectMessage)
                    .author(daemon)
                    .pubkeys(trade_pubkeys.iter().copied())
                    .limit(0),
                None => Filter::new()
                    .kind(NostrKind::GiftWrap)
                    .pubkeys(trade_pubkeys.iter().copied())
                    .limit(0),
            }
        }
    }
}

/// Max stored events fetched per one-shot backfill request.
pub(super) const BACKFILL_LIMIT: usize = 200;

/// Pure transport-aware builder for the batch backfill filter.
///
/// Builds a fresh filter (NOT wrapping `dm_live_filter`, which sets
/// `.limit(0)` for live-only subscriptions!) with `.since(last_sync - 3d)`
/// and a positive `.limit(BACKFILL_LIMIT)` so NIP-01 relays actually return
/// historical events missed while offline.
#[allow(deprecated)] // Transport::GiftWrap: v1 must keep working until mostrod 0.19
pub(super) fn dm_backfill_filter(
    transport: Transport,
    daemon_pubkey: Option<PublicKey>,
    trade_pubkeys: &[PublicKey],
    last_sync_secs: i64,
) -> Filter {
    let since_secs = last_sync_secs.saturating_sub(BACKFILL_SLACK_SECS).max(0);
    let since = nostr::types::time::Timestamp::from(since_secs as u64);
    match transport {
        Transport::Nip44Direct => match daemon_pubkey {
            Some(daemon) => Filter::new()
                .kind(NostrKind::PrivateDirectMessage)
                .author(daemon)
                .pubkeys(trade_pubkeys.iter().copied())
                .since(since)
                .limit(BACKFILL_LIMIT),
            None => Filter::new()
                .kind(NostrKind::GiftWrap)
                .pubkeys(trade_pubkeys.iter().copied())
                .since(since)
                .limit(BACKFILL_LIMIT),
        },
    }
}

/// Build a filter that subscribes to all Mostro DMs addressed to any of the
/// given active trade pubkeys, on the current daemon's transport.
///
/// IMPORTANT: do NOT use `.since(...)` for live gift-wrap subscriptions — the
/// daemon randomizes gift-wrap `created_at` to defeat timing correlation, so
/// `since(now)` won't match new events. We use `.limit(0)` for "new only".
/// `.since()` is only safe on a one-shot `fetch_events` backfill (see
/// [`backfill_filter`]). This filter rebuilds reactively when the daemon's
/// `protocol_version` flips transport (via the `MOSTRO_NODE_CONFIG` signal
/// read inside [`current_transport_and_daemon`]).
pub fn active_trade_filter(trade_pubkeys: &[PublicKey]) -> Filter {
    let (transport, daemon_pk) = current_transport_and_daemon();
    dm_live_filter(transport, daemon_pk, trade_pubkeys)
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
/// Ensures every relay in `relays` is added to the `nostr-sdk` pool (`GOSSIP`
/// capability, `SleepWhenIdle::Disabled`, respecting `BLOCKED_RELAYS` and E2E
/// override) BEFORE issuing `FetchTarget::Targeted` so targeted queries never
/// silently miss relays absent from the pool.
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
    let targets: Vec<(nostr::types::RelayUrl, Vec<Filter>)> = connected
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .map(|u| (u, filters.clone()))
        .collect();
    let target = if targets.is_empty() {
        nostr_client::FetchTarget::Auto(filters)
    } else {
        nostr_client::FetchTarget::Targeted(targets)
    };
    nostr_client::fetch_with_client(&client, target, profile)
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
) -> Filter {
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

/// Read the persisted `(account, daemon)`-scoped backfill cursor.
pub(super) fn read_backfill_cursor_for(account_pk: Option<&str>, daemon_hex: &str) -> i64 {
    let key = backfill_cursor_key(account_pk, daemon_hex);
    crate::platform::storage::get::<i64>(&key).unwrap_or(0)
}

/// Persist the `(account, daemon)`-scoped backfill cursor.
pub(super) fn write_backfill_cursor_for(account_pk: Option<&str>, daemon_hex: &str, secs: i64) {
    let key = backfill_cursor_key(account_pk, daemon_hex);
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
    }
    map
}

pub async fn backfill_active_trades() {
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
    }

    if by_daemon.is_empty() {
        return;
    }

    let mut applied = 0usize;
    for batch in by_daemon.into_values() {
        if !crate::stores::auth_store::session_current(session) {
            return;
        }
        let all_pks: Vec<PublicKey> = batch.routes.keys().copied().collect();
        if all_pks.is_empty() {
            continue;
        }
        let last_sync = read_backfill_cursor_for(account_pk.as_deref(), &batch.daemon_hex);
        let filters: Vec<Filter> = all_pks
            .chunks(50)
            .map(|chunk| {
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
                Some(entries) => entries,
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
            super::super::dedup::mark_seen(event.id);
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
            let Some(matched) = select_matching_trade(candidates, inner.id, inner.request_id)
            else {
                log::debug!(
                    "backfill: could not disambiguate event {} among {} trades sharing pubkey {}",
                    event.id,
                    candidates.len(),
                    recipient
                );
                continue;
            };
            let order_id = &matched.order_id;
            let payload = inner.payload.clone();
            let my_pk_hex = tk.public_key().to_hex();

            let mut trade = match super::super::trade_store::find_by_order_id(order_id) {
                Some(t) => t,
                None => continue,
            };
            let trade_before = trade.clone();
            let original_order_id = trade.order_id.clone();
            let old_status = trade.status;
            let allow_payment_failed_recovery = action == mostro_core::prelude::Action::AddInvoice;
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
            if let Some(ns) = new_status {
                trade = super::super::trade_store::apply_status_with_recovery(
                    &trade,
                    ns,
                    allow_payment_failed_recovery,
                );
            }
            if trade.status != old_status || trade != trade_before {
                log::info!(
                    "backfill: trade {} status {:?} → {:?}",
                    trade.order_id,
                    old_status,
                    trade.status
                );
                if original_order_id != trade.order_id
                    && (original_order_id.starts_with("maker-")
                        || original_order_id.starts_with("taker-")
                        || original_order_id.starts_with("range-child-pending-"))
                {
                    super::super::trade_store::remove(&original_order_id);
                }
                super::super::trade_store::upsert(trade.clone());
                applied += 1;
                if trade.status.is_terminal() {
                    super::super::waiter::prune_waiters_for_order(&trade.order_id);
                }
            }
        }

        write_backfill_cursor_for(account_pk.as_deref(), &batch.daemon_hex, now_secs);
    }

    if applied > 0 && crate::stores::auth_store::session_current(session) {
        let _ = super::super::trade_store::publish().await;
    }
    log::info!("backfill complete: {} trade(s) updated", applied);
}

/// Build a filter for live updates to a specific order (kind 38383, NIP-33).
/// Safe to use `.since(...)` here — order events are not anonymized.
#[cfg(test)]
pub fn order_live_filter(maker_pubkey: PublicKey, d_tag: &str) -> Filter {
    Filter::new()
        .kind(NostrKind::Custom(38383))
        .author(maker_pubkey)
        .identifier(d_tag)
        .limit(0)
}

/// Build a filter for kind 38385 (Mostro node info) discovery.
#[cfg(test)]
pub fn node_info_filter() -> Filter {
    Filter::new()
        .kind(NostrKind::Custom(38385))
        .custom_tag(SingleLetterTag::from_char('z').unwrap(), "info")
        .custom_tag(SingleLetterTag::from_char('y').unwrap(), "mostro")
        .limit(0)
}

/// Fetch, authenticate (`MOSTRO-075`), and apply the daemon's latest kind-38385
/// info event to `KNOWN_DAEMONS`, `MOSTRO_NODE_CONFIG`, and `MOSTRO_NODE_INFO`.
pub async fn fetch_and_apply_daemon_info(
    node_pubkey: PublicKey,
    relays: &[String],
) -> Option<super::super::node_config::MostroNodeInfo> {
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
            super::super::node_config::update_pow_from_event(event);
            return Some(info);
        }
    }
    None
}

/// Fetch the daemon's current base PoW requirement from kind-38385 events
/// (hydrating all daemon capabilities in the process).
pub async fn fetch_daemon_pow(node_pubkey: PublicKey, relays: &[String]) -> Option<u8> {
    fetch_and_apply_daemon_info(node_pubkey, relays)
        .await
        .map(|info| info.pow)
}

/// Determine the effective PoW difficulty to use when sending a specific
/// [`Action`] to a Mostro daemon.
///
/// Always hydrates the full kind-38385 info event when `info_updated_at == 0`
/// or `MOSTRO_NODE_INFO` is unpopulated (never short-circuiting on `pow > 0`
/// while `pow_first_contact` or capabilities are still unknown).
pub async fn resolve_effective_pow_for_action(
    node: &super::super::node_config::MostroNodeConfig,
    node_pk: PublicKey,
    action: &Action,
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
        return fresh_cfg.effective_pow_for_action(action);
    }
    if dioxus::core::Runtime::try_current().is_some() {
        use crate::stores::entity_store::EntityStoreExt;
        let key = node_pk.to_hex().to_ascii_lowercase();
        if let Some(known) = super::super::node_config::KNOWN_DAEMONS
            .resolve()
            .peek_entry(&key)
        {
            return known.effective_pow_for_action(action);
        }
    }
    node.effective_pow_for_action(action)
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

