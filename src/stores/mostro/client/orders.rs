#![allow(unused_imports)]
use super::*;
use crate::stores::nostr_client;
use crate::stores::publish_queue::{self, types::QueueEventType};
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

/// Build a filter for kind 38386 dispute events from a daemon.
///
/// Used by the background monitor to pick up dispute status changes
/// (e.g. auto-close on cooperative cancel or release during dispute —
/// see `mostro/src/app/dispute.rs:252-334`). Without this, the local
/// `DISPUTES` cache goes stale after the initial `DisputeInitiatedBy*`
/// action, and the user never sees the dispute resolution status.
pub fn dispute_status_filter(daemon_pubkey: PublicKey) -> Filter {
    Filter::new()
        .kind(NostrKind::Custom(
            super::super::dispute_store::DISPUTE_EVENT_KIND,
        ))
        .author(daemon_pubkey)
}

/// Local-storage key for the high-water mark of the backfill cursor.
///
/// Updated after each successful backfill to `now_secs()`. Read at the start
/// of each backfill to compute `since = max(0, last_sync - 3 days)`. The 3-day
/// slack covers `nostr::nips::nip59::RANGE_RANDOM_TIMESTAMP_TWEAK = 0..172800`
/// (up to 2 days of `created_at` randomization on gift-wrap envelopes) plus
/// 1 day of margin for relay propagation delay.
const LAST_TRADE_BACKFILL_KEY: &str = "mostro_last_trade_backfill_secs";

/// 3-day slack window for the backfill `since` cursor.
///
/// See `LAST_TRADE_BACKFILL_KEY` doc for rationale.
pub(super) const BACKFILL_SLACK_SECS: i64 = 3 * 86_400;

/// Build a one-shot backfill filter covering Mostro DMs addressed to any of
/// the given trade pubkeys since `last_sync - 3 days`, on the current
/// daemon's transport.
///
/// Per `active_trade_filter`'s doc, `.since()` is safe for one-shot
/// `fetch_events` calls (where we tolerate re-processing already-seen events
/// via the dedup LRU) but NOT for long-lived subscriptions (where it would
/// drop new events whose randomized `created_at` falls before the cursor).
pub fn backfill_filter(
    trade_pubkeys: &[PublicKey],
    last_sync_secs: i64,
) -> Filter {
    let (transport, daemon_pk) = current_transport_and_daemon();
    dm_backfill_filter(transport, daemon_pk, trade_pubkeys, last_sync_secs)
}

/// Read the persisted backfill cursor from `platform::storage`.
///
/// Returns 0 on first run (full 3-day backfill) or storage failure.
pub(super) fn read_backfill_cursor() -> i64 {
    crate::platform::storage::get::<i64>(LAST_TRADE_BACKFILL_KEY).unwrap_or(0)
}

/// Persist the backfill cursor to `platform::storage`.
pub(super) fn write_backfill_cursor(secs: i64) {
    let _ = crate::platform::storage::set(LAST_TRADE_BACKFILL_KEY, &secs);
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
///
/// The 3-day window is required because gift-wrap envelopes have randomized
/// `created_at` (see `nostr::nips::nip59::RANGE_RANDOM_TIMESTAMP_TWEAK =
/// 0..172800` — up to 2 days back). Re-processed events are deduped via
/// `dedup::SEEN_EVENTS`.
/// Resolve the configured Mostro daemon's relays as parsed [`RelayUrl`]s
/// (falling back to default P2P relays when unconfigured).
///
/// Mostro relays are registered with `RelayCapabilities::GOSSIP` so untargeted
/// `FetchTarget::Auto` / `SubTarget::Auto` calls skip them. Every Mostro fetch
/// and subscription should target these URLs explicitly.
pub fn daemon_relay_urls() -> Vec<nostr::types::RelayUrl> {
    crate::stores::relay::specialty::resolve_p2p_relay_urls()
        .into_iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(&u).ok())
        .collect()
}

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

/// Build a multi-valued routing map from trade pubkey → monitored trade entries.
/// Includes active trades PLUS terminal trades with unclaimed bond payouts,
/// unrated success, or within the 24h post-terminal grace window.
pub fn build_trade_route_map() -> HashMap<PublicKey, Vec<TradeRouteEntry>> {
    let keys = match super::super::keys::try_get() {
        Some(k) => k,
        None => return HashMap::new(),
    };
    let mut map: HashMap<PublicKey, Vec<TradeRouteEntry>> = HashMap::new();
    for trade in super::super::trade_store::monitored_trades_for_daemon() {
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
            map.entry(pk).or_default().push(TradeRouteEntry {
                trade_index: trade.trade_index.unwrap_or(0),
                order_id: trade.order_id.clone(),
                privacy_mode: trade.privacy_mode,
                last_request_id: trade.last_request_id,
            });
        }
        // Also listen on any pending maker key-rotation target so late ACKs
        // arriving after the 15s wait still unwrap and finalize cleanly.
        if let (Some(rot_pk_hex), Some(rot_idx)) = (
            trade.pending_rotation_pubkey.as_deref(),
            trade.pending_rotation_index,
        ) && let Ok(rot_pk) = PublicKey::from_hex(rot_pk_hex)
        {
            map.entry(rot_pk).or_default().push(TradeRouteEntry {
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

    let route_map = build_trade_route_map();
    if route_map.is_empty() {
        return;
    }
    let Some(expected_daemon) = configured_daemon_pubkey() else {
        log::warn!("mostro: no daemon configured; skipping trade backfill");
        return;
    };
    let all_pks: Vec<PublicKey> = route_map.keys().copied().collect();
    let last_sync = read_backfill_cursor();
    let filter = backfill_filter(&all_pks, last_sync);

    let client = match crate::stores::nostr_client::get_client() {
        Some(c) => c,
        None => return,
    };

    ensure_node_relays_connected().await;
    let relay_urls = daemon_relay_urls();
    let target = if relay_urls.is_empty() {
        crate::stores::nostr_client::FetchTarget::Auto(vec![filter])
    } else {
        let targets: Vec<_> = relay_urls
            .into_iter()
            .map(|u| (u, vec![filter.clone()]))
            .collect();
        crate::stores::nostr_client::FetchTarget::Targeted(targets)
    };

    let events = match crate::stores::nostr_client::fetch_with_client(
        &client,
        target,
        crate::stores::nostr_client::FetchProfile::Slow,
    )
    .await
    {
        Ok(events) => events,
        Err(e) => {
            log::debug!("backfill fetch failed (non-fatal): {e}");
            return;
        }
    };

    let now_secs = crate::platform::timestamp::now_secs() as i64;
    let mut ordered_events: Vec<Event> = events.into_iter().collect();
    ordered_events.sort_by_key(|e| (e.created_at, e.id));
    let mut applied = 0usize;
    for event in ordered_events {
        if super::super::dedup::is_seen(&event.id) {
            continue;
        }

        let recipient = match event.tags.public_keys().next() {
            Some(pk) => pk,
            None => continue,
        };
        let candidates = match route_map.get(&recipient) {
            Some(entries) => entries,
            None => continue,
        };
        let keys = match super::super::keys::try_get() {
            Some(k) => k,
            None => continue,
        };
        // All entries sharing `recipient` share the same decryption key.
        // Honor `first.trade_index > 0` for both Reputation and Full Privacy trades
        // (legacy pre-upgrade privacy trades have `trade_index == 0` -> `None`).
        let first = &candidates[0];
        let tk = match keys.get_trade_key_for_trade(
            if first.trade_index > 0 { Some(first.trade_index) } else { None },
            first.privacy_mode,
        ) {
            Ok(k) => k,
            Err(_) => continue,
        };

        let unwrapped = match unwrap_mostro_response_from(&event, &tk, &expected_daemon).await {
            Ok(Some(u)) => u,
            Ok(None) => continue,
            Err(_) => continue,
        };
        // Mark seen ONLY AFTER signature/decryption verification succeeds
        // (prevents pre-verify event-ID censorship poisoning).
        super::super::dedup::mark_seen(event.id);
        let inner = unwrapped.message.get_inner_message_kind();
        let action = unwrapped
            .message
            .inner_action()
            .unwrap_or(mostro_core::prelude::Action::CantDo);
        // Never treat account-scoped restore/info replies as trade updates.
        if matches!(
            action,
            mostro_core::prelude::Action::RestoreSession
                | mostro_core::prelude::Action::LastTradeIndex
                | mostro_core::prelude::Action::Orders
                | mostro_core::prelude::Action::UserInfo
        ) {
            continue;
        }
        let Some(matched) = select_matching_trade(candidates, inner.id, inner.request_id) else {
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
        let old_status = trade.status;
        let (new_status, toasts) = apply_mostro_action_from(
            &mut trade,
            action,
            &payload,
            unwrapped.sender,
            &expected_daemon,
            &my_pk_hex,
        );
        for t in toasts {
            let body = t.body.unwrap_or_default();
            super::super::enqueue_background_toast(t.title, body);
        }
        if let Some(ns) = new_status {
            trade = super::super::trade_store::apply_status(&trade, ns);
        }
        if trade.status != old_status || trade != trade_before {
            log::info!(
                "backfill: trade {order_id} status {:?} → {:?}",
                old_status,
                trade.status
            );
            super::super::trade_store::upsert(trade.clone());
            applied += 1;
            if trade.status.is_terminal() {
                super::super::waiter::prune_waiters_for_order(&trade.order_id);
            }
        }
    }

    if applied > 0 {
        let _ = super::super::trade_store::publish().await;
    }
    write_backfill_cursor(now_secs);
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
/// info event to `MOSTRO_NODE_CONFIG` and `MOSTRO_NODE_INFO`.
pub async fn fetch_and_apply_daemon_info(
    node_pubkey: PublicKey,
    relays: &[String],
) -> Option<super::super::node_config::MostroNodeInfo> {
    let client = crate::stores::nostr_client::get_client()?;
    let filter = Filter::new()
        .author(node_pubkey)
        .kind(NostrKind::Custom(38385))
        .identifier(node_pubkey.to_hex())
        .limit(5);
    let mut target_urls: Vec<nostr::types::RelayUrl> = relays
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .collect();
    for fallback in daemon_relay_urls() {
        if !target_urls.contains(&fallback) {
            target_urls.push(fallback);
        }
    }
    let fetch_target = if target_urls.is_empty() {
        crate::stores::nostr_client::FetchTarget::Auto(vec![filter])
    } else {
        let targets: Vec<_> = target_urls
            .into_iter()
            .map(|u| (u, vec![filter.clone()]))
            .collect();
        crate::stores::nostr_client::FetchTarget::Targeted(targets)
    };
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        fetch_target,
        crate::stores::nostr_client::FetchProfile::Slow,
    )
    .await
    .ok()?;
    let mut candidates: Vec<&Event> = events
        .iter()
        .filter(|e| e.pubkey == node_pubkey)
        .collect();
    candidates.sort_by_key(|e| std::cmp::Reverse(e.created_at));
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
    let needs_hydrate = node.info_updated_at == 0
        || super::super::node_config::MOSTRO_NODE_INFO
            .try_read()
            .map(|g| g.is_none())
            .unwrap_or(true);
    if needs_hydrate {
        ensure_node_relays_connected().await;
        let _ = fetch_and_apply_daemon_info(node_pk, &node.relays).await;
    }
    if let Some(fresh_cfg) = super::super::node_config::try_get()
        && matches_pubkey(&fresh_cfg.pubkey, &node_pk)
    {
        return fresh_cfg.effective_pow_for_action(action);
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

