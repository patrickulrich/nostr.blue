#![allow(unused_imports)]
use super::*;
use crate::stores::nostr_client;
use crate::stores::publish_queue::{self, types::QueueEventType};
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

/// Pure transport-aware builder for the batch backfill filter (adds
/// `.since(last_sync - 3d)` to the live shape; no limit so the one-shot
/// `fetch_events` returns everything in the window).
#[allow(deprecated)] // Transport::GiftWrap: v1 must keep working until mostrod 0.19
pub(super) fn dm_backfill_filter(
    transport: Transport,
    daemon_pubkey: Option<PublicKey>,
    trade_pubkeys: &[PublicKey],
    last_sync_secs: i64,
) -> Filter {
    let since_secs = last_sync_secs.saturating_sub(BACKFILL_SLACK_SECS).max(0);
    dm_live_filter(transport, daemon_pubkey, trade_pubkeys)
        .since(nostr::types::time::Timestamp::from(since_secs as u64))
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
pub async fn backfill_active_trades() {
    // Short-circuit if a backfill is already running. `swap` returns the
    // previous value; `true` means another caller owns it. The guard resets
    // the flag when this function returns (or panics).
    if IS_BACKFILLING.swap(true, Ordering::SeqCst) {
        log::debug!("backfill_active_trades already in progress; skipping");
        return;
    }
    let _guard = BackfillGuard;

    let key_map = build_trade_key_map();
    if key_map.is_empty() {
        return;
    }
    // Resolve the expected daemon once: every envelope below is
    // authenticated against this key. No config → nothing to verify
    // against → do not apply anything (fail closed).
    let Some(expected_daemon) = configured_daemon_pubkey() else {
        log::warn!("mostro: no daemon configured; skipping trade backfill");
        return;
    };
    let all_pks: Vec<PublicKey> = key_map.keys().cloned().collect();
    let last_sync = read_backfill_cursor();
    let filter = backfill_filter(&all_pks, last_sync);

    let client = match crate::stores::nostr_client::get_client() {
        Some(c) => c,
        None => return,
    };

    let events = match crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Auto(vec![filter]),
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
    let mut applied = 0usize;
    for event in events.into_iter() {
        // Dedup against the global LRU so we don't double-apply events that
        // were already processed by a prior backfill or the live subscription.
        if super::super::dedup::is_seen(&event.id) {
            continue;
        }
        super::super::dedup::mark_seen(event.id);

        let recipient = match event.tags.public_keys().next() {
            Some(pk) => pk,
            None => continue,
        };
        let (trade_index, order_id) = match key_map.get(&recipient) {
            Some(entry) => entry,
            None => continue,
        };
        let keys_state = super::super::keys::try_get();
        let keys = match keys_state {
            Some(k) => k,
            None => continue,
        };
        let tk = match keys.get_trade_key_by_index(*trade_index) {
            Ok(k) => k,
            Err(_) => continue,
        };

        let unwrapped = match unwrap_mostro_response_from(&event, &tk, &expected_daemon).await {
            Ok(Some(u)) => u,
            Ok(None) => continue,
            Err(_) => continue,
        };
        let action = unwrapped
            .message
            .inner_action()
            .unwrap_or(mostro_core::prelude::Action::CantDo);
        let payload = unwrapped.message.get_inner_message_kind().payload.clone();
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
        // Phase 2.3 (M4/M8): surface toasts from the backfill path too
        // (e.g., a CantDo reason or BondSlashed that arrived while offline).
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

/// Fetch the daemon's current PoW requirement from kind 38385 events.
/// Returns `None` if the info event can't be fetched or has no `pow` tag.
pub async fn fetch_daemon_pow(node_pubkey: PublicKey, relays: &[String]) -> Option<u8> {
    let client = crate::stores::nostr_client::get_client()?;
    let filter = Filter::new()
        .author(node_pubkey)
        .kind(NostrKind::Custom(38385))
        .limit(1);
    let urls: Vec<nostr::types::url::Url> = relays.iter().filter_map(|u| nostr::types::url::Url::parse(u).ok()).collect();
    let targets: Vec<_> = urls
        .iter()
        .filter_map(|u| nostr::types::url::RelayUrl::parse(u.as_str()).ok())
        .map(|u| (u, vec![filter.clone()]))
        .collect();
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        crate::stores::nostr_client::FetchTarget::Targeted(targets),
        crate::stores::nostr_client::FetchProfile::Slow,
    )
    .await
    .ok()?;
    let event = events.iter().max_by_key(|e| e.created_at)?;
    for tag in event.tags.iter() {
        if tag.kind() == "pow"
            && let Some(val) = tag.content() {
                return val.parse().ok();
            }
    }
    Some(0)
}

/// Determine the effective PoW difficulty to use when sending a Mostro message.
///
/// If the cached `node.pow` is already non-zero we trust it (the live
/// subscription on the P2P home page keeps it fresh via
/// [`super::super::node_config::update_pow_from_event`]).
///
/// When `node.pow` is `0` (never initialised, e.g. the user went straight
/// to "Create Order" without visiting the P2P home page), we proactively
/// fetch the daemon's kind-38385 info event and read its `pow` tag.
/// On success the cached config is updated so subsequent sends skip the
/// fetch.
///
/// Falls back to `0` on any error (client missing, relay timeout, etc.).
pub async fn resolve_effective_pow(
    node: &super::super::node_config::MostroNodeConfig,
    node_pk: PublicKey,
) -> u8 {
    if node.pow > 0 {
        return node.pow;
    }
    // Slow path: PoW is unknown (cold start). Ensure daemon relays are in
    // the pool and connected before fetching the kind-38385 info event.
    // Without this, callers like `request_restore_inner` that don't
    // explicitly call `ensure_node_relays_connected` will fail silently —
    // `fetch_events_from` returns `RelayNotFound` for relays not in the pool.
    ensure_node_relays_connected().await;
    match fetch_daemon_pow(node_pk, &node.relays).await {
        Some(fetched) if fetched > 0 => {
            if let Some(mut cfg) = super::super::node_config::try_get() {
                cfg.pow = fetched;
                let _ = super::super::save_node_config(cfg).await;
            }
            fetched
        }
        _ => 0,
    }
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

/// Build a one-shot backfill filter for Mostro DMs addressed to a single
/// trade pubkey, on the current daemon's transport. Uses `.since()` +
/// `.limit(200)` to fetch historical events that may have been missed before
/// the live subscription was active.
pub fn active_trade_backfill_filter(
    trade_pubkey: PublicKey,
    since: Timestamp,
) -> Filter {
    let (transport, daemon_pk) = current_transport_and_daemon();
    dm_live_filter(transport, daemon_pk, std::slice::from_ref(&trade_pubkey))
        .since(since)
        .limit(200)
}

/// Build a map from trade pubkey → (trade_index, order_id) for all active trades.
/// Used for O(1) routing of incoming GiftWraps: read the outer `p` tag,
/// look up which trade it belongs to, then unwrap with the correct key.
///
/// Phase 1.5 (C3): previously this skipped trades with `trade_index == None`,
/// which silently disabled background monitoring for ALL privacy-mode trades
/// (in privacy mode, identity == trade key, so `trade_index` is set to `None`
/// by `flow::maybe_trade_index`). The fix is to look up the trade pubkey from
/// the persisted `my_trade_pubkey` field first (set at take/create time),
/// then fall back to deriving from `trade_index` when present.
pub fn build_trade_key_map() -> std::collections::HashMap<PublicKey, (u32, String)> {
    let keys_state = super::super::keys::try_get();
    let keys = match keys_state {
        Some(k) => k,
        None => return std::collections::HashMap::new(),
    };
    let mut map = std::collections::HashMap::new();
    for trade in super::super::trade_store::active_trades_for_daemon() {
        // Preferred path: use the persisted trade pubkey (works for both
        // privacy-mode and normal-mode trades, doesn't require derivation).
        if let Some(pk_hex) = trade.my_trade_pubkey.as_ref()
            && let Ok(pk) = super::super::helpers::parse_node_pubkey(pk_hex) {
                let idx = trade.trade_index.unwrap_or(0);
                map.insert(pk, (idx, trade.order_id.clone()));
                continue;
            }
        // Fallback: derive from trade_index. Required for restored trades
        // where `my_trade_pubkey` isn't populated yet (Phase 3.3 will fix
        // the restore path to populate it).
        if let Some(idx) = trade.trade_index
            && let Ok(tk) = keys.get_trade_key_by_index(idx) {
                map.insert(tk.public_key(), (idx, trade.order_id.clone()));
            }
    }
    map
}

