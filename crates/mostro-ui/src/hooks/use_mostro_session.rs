//! Single authoritative multi-daemon Mostro live session manager.
//!
//! Always mounted in the root `Layout` (`routes/watchers.rs`). Subscribes
//! reactively across ALL daemons hosting monitored trades using at most
//! **2 REQs per relay** via `use_relay_subscription_targets`:
//! 1. One multi-daemon DM subscription (`kind 14`, per-daemon `authors=[daemon]`,
//!    chunked `<= 50` `#p` trade keys + active daemon identity key).
//! 2. One multi-daemon peer & solver chat subscription (`kind 14`, chunked
//!    `<= 50` `authors=[K_sign]` per relay, guarded by `ChannelGuard`).
//!
//! Also hosts active daemon live metadata subscriptions (`kind 38385` node info,
//! `kind 38389` health telemetry, and `kind 30078` `d="mostro-rates"`) so live
//! exchange rates and health work across Hub, Create, Trade Detail, and Node Info.

use nostrblue_protocol::CompactSortExt;
use crate::hooks::use_mostro_chat_channel::ChannelGuard;
use crate::stores::mostro::client::{
    apply_mostro_action_from, build_trade_route_map_all_daemons, select_matching_trade,
    unwrap_mostro_response_from, TradeRouteEntry,
};
use crate::stores::mostro::restore::handle_restore_event;
use crate::stores::mostro::{
    apply_status_for_action, chat, chat_log, chat_read_state, dedup, emit_toasts,
    TradeRole, TradeStatus,
    enqueue_background_toast, find_by_order_id, health_store, node_config, notification_store,
    notifications, parse_node_pubkey, publish_trades, remove_trade, request_last_trade_index,
    trade_store, try_get as try_get_mostro_keys, try_get_node_config, upsert_trade, waiter,
    ACTIVE_TRADE_CHAT_CHANNEL, ACTIVE_TRADE_VIEW_ID, MOSTRO_KEYS, MOSTRO_NODE_CONFIG, TRADE_UNREAD,
};
use dioxus::prelude::*;
use mostro_core::chat::SharedKey;
use mostro_core::prelude::{Action as MostroAction, CantDoReason, Payload as MostroPayload};
use nostr::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

const MAX_PUBKEYS_PER_FILTER: usize = 50;

/// Mount the global Mostro session manager. Call once from `routes/watchers.rs`.
pub fn use_mostro_session() {
    let client_initialized = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
    let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();
    let user_relays_applied = *crate::stores::nostr_client::USER_RELAYS_APPLIED.read();
    let client_gen = crate::stores::nostr_client::client_generation();
    let relays_gate_ready = client_initialized && (!has_signer || user_relays_applied);

    // Reactive list of canonical relay URLs confirmed added to the nostr-sdk pool.
    let mut connected_daemon_relays: Signal<Vec<String>> = use_signal(Vec::new);
    let relay_stale = crate::hooks::use_stale_guard();

    let desired_relays_memo = use_memo(move || {
        let _ver = *trade_store::TRADES_LIST_VERSION.read();
        let _cfg = MOSTRO_NODE_CONFIG.read();
        node_config::monitored_daemon_relays()
    });

    // Async pool-membership gate: add & connect all monitored daemon relays
    // (`GOSSIP`, `SleepWhenIdle::Disabled`, respecting `BLOCKED_RELAYS` & E2E)
    // BEFORE targeted subscriptions arm.
    let desired_relays = desired_relays_memo.read().clone();
    use_effect(use_reactive!(
        |(relays_gate_ready, client_gen, desired_relays)| {
            let _ = client_gen;
            if !relays_gate_ready || desired_relays.is_empty() {
                if !connected_daemon_relays.peek().is_empty() {
                    connected_daemon_relays.set(Vec::new());
                }
                return;
            }
            let stamp = relay_stale.bump();
            spawn(async move {
                let Some(client) = crate::stores::nostr_client::get_client() else {
                    return;
                };
                let mut pool_urls =
                    crate::stores::relay::specialty::ensure_p2p_relays_connected_for(
                        &client,
                        &desired_relays,
                    )
                    .await;
                if relay_stale.is_stale(stamp) {
                    return;
                }
                pool_urls.sort();
                pool_urls.dedup();
                if *connected_daemon_relays.peek() != pool_urls {
                    connected_daemon_relays.set(pool_urls);
                }
            });
        }
    ));

    let pool_relays_set: BTreeSet<String> =
        connected_daemon_relays.read().iter().cloned().collect();

    // Memoized multi-daemon DM route map & canonical per-relay targets (`<= 1` REQ/relay).
    let dm_plan = use_memo(move || {
        let _ver = *trade_store::TRADES_LIST_VERSION.read();
        let _keys = MOSTRO_KEYS.read();
        let _cfg = MOSTRO_NODE_CONFIG.read();
        let keys_state = try_get_mostro_keys();
        let identity_pk = keys_state.as_ref().map(|k| k.identity_keys.public_key());
        let active_cfg = try_get_node_config();
        let active_daemon_pk = active_cfg
            .as_ref()
            .and_then(|c| parse_node_pubkey(&c.pubkey).ok());

        let route_map = build_trade_route_map_all_daemons();
        let mut daemon_relays: HashMap<PublicKey, Vec<String>> = HashMap::new();
        for trade in trade_store::monitored_trades_all_daemons() {
            if let Ok(resolved) = node_config::resolve_daemon_for_trade(&trade) {
                let entry = daemon_relays.entry(resolved.pubkey).or_default();
                for r in resolved.config.relays {
                    if !entry.contains(&r) {
                        entry.push(r);
                    }
                }
            }
        }
        if let (Some(dpk), Some(cfg)) = (active_daemon_pk, active_cfg.as_ref()) {
            let entry = daemon_relays.entry(dpk).or_default();
            for r in &cfg.relays {
                if !entry.contains(r) {
                    entry.push(r.clone());
                }
            }
        }
        (route_map, daemon_relays, active_daemon_pk, identity_pk)
    });

    let dm_targets = {
        let (route_map, daemon_relays, active_daemon_pk, identity_pk) = dm_plan.read().clone();
        if pool_relays_set.is_empty() {
            Vec::new()
        } else {
            build_multi_daemon_dm_targets(
                &route_map,
                &daemon_relays,
                active_daemon_pk,
                identity_pk,
                &pool_relays_set,
            )
        }
    };

    let identity_keys_for_cb = try_get_mostro_keys().map(|k| k.identity_keys);
    let active_daemon_pk_for_cb = try_get_node_config()
        .and_then(|c| parse_node_pubkey(&c.pubkey).ok());

    crate::hooks::use_relay_subscription_targets(
        dm_targets,
        None,
        move |event: &nostr::event::Event| {
            if dedup::is_seen(&event.id) {
                return;
            }
            let event = event.clone();
            let id_keys = identity_keys_for_cb.clone();
            let active_daemon_pk = active_daemon_pk_for_cb;
            let session = crate::stores::auth_store::session_generation();
            spawn(async move {
                if !crate::stores::auth_store::session_current(session) {
                    return;
                }
                let recipient_pk = match event.tags.public_keys().next() {
                    Some(pk) => pk,
                    None => return,
                };

                // Step 1: Account-scoped restore/info replies addressed to the
                // identity key from the active daemon.
                if let Some(ref ik) = id_keys
                    && recipient_pk == ik.public_key()
                    && active_daemon_pk.is_some_and(|dpk| dpk == event.pubkey)
                    && handle_restore_event(&event, ik).await
                {
                    dedup::mark_seen(event.id);
                    return;
                }
                if !crate::stores::auth_store::session_current(session) {
                    return;
                }

                // Step 2: Multi-daemon trade routing pinned strictly to
                // `(event.pubkey, recipient_pk)`.
                let rm = build_trade_route_map_all_daemons();
                let daemon_pk = event.pubkey;
                let Some(candidates) = rm.get(&(daemon_pk, recipient_pk)) else {
                    return;
                };
                let Some(keys) = try_get_mostro_keys() else {
                    return;
                };
                let first = &candidates[0];
                let Ok(tk) = keys.get_trade_key_for_trade(
                    if first.trade_index > 0 {
                        Some(first.trade_index)
                    } else {
                        None
                    },
                    first.privacy_mode,
                ) else {
                    return;
                };

                let unwrapped =
                    match unwrap_mostro_response_from(&event, &tk, &daemon_pk).await {
                        Ok(Some(u)) => u,
                        Ok(None) => return,
                        Err(e) => {
                            log::debug!("mostro session unwrap failed: {e}");
                            return;
                        }
                    };
                if !crate::stores::auth_store::session_current(session) {
                    return;
                }

                let inner = unwrapped.message.get_inner_message_kind();
                let action = unwrapped
                    .message
                    .inner_action()
                    .unwrap_or(MostroAction::CantDo);

                if matches!(
                    action,
                    MostroAction::RestoreSession
                        | MostroAction::LastTradeIndex
                        | MostroAction::Orders
                        | MostroAction::UserInfo
                ) {
                    if active_daemon_pk.is_some_and(|dpk| dpk == daemon_pk)
                        && crate::stores::mostro::restore::handle_restore_message_from_session(
                            action,
                            &unwrapped.message,
                            &keys,
                        )
                    {
                        dedup::mark_seen(event.id);
                    }
                    return;
                }

                let Some(matched) = select_matching_trade(candidates, inner.id, inner.request_id)
                else {
                    log::debug!(
                        "mostro session: unable to disambiguate {action:?} among {} trades on {}",
                        candidates.len(),
                        recipient_pk
                    );
                    return;
                };
                // Mark seen ONLY AFTER verification AND routing/disambiguation succeeded.
                dedup::mark_seen(event.id);
                let matched_order_id = matched.order_id.clone();

                // Wake any TradeDetail button waiter immediately.
                waiter::try_satisfy_waiter(
                    &matched_order_id,
                    inner.request_id,
                    unwrapped.message.clone(),
                );
                if let Some(msg_uuid) = inner.id {
                    let uuid_str = msg_uuid.to_string();
                    if uuid_str != matched_order_id {
                        waiter::try_satisfy_waiter(
                            &uuid_str,
                            inner.request_id,
                            unwrapped.message.clone(),
                        );
                    }
                }

                let Some(mut trade) = find_by_order_id(&matched_order_id) else {
                    return;
                };

                let trade_before = trade.clone();
                let original_order_id = trade.order_id.clone();
                let old_status = trade.status;
                let payload = inner.payload.clone();
                let my_pk_hex = tk.public_key().to_hex();

                // Handle range-child `Action::NewOrder` BEFORE `apply_mostro_action_from`
                // mutates `trade.order_id`: consume any persisted `pending_next_trades`
                // binding (`H19`), inherit `parent.privacy_mode`, and link `parent.child_order_id`.
                if action == MostroAction::NewOrder
                    && let Some(MostroPayload::Order(ref ord)) = payload
                    && let Some(real_id) = ord.id
                {
                    let persisted_bind = trade
                        .trade_index
                        .and_then(crate::stores::mostro::trade_store::take_pending_next_trade_by_index);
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
                            && let Some(mut parent) = find_by_order_id(parent_id)
                        {
                            parent.child_order_id = Some(real_id_str.clone());
                            upsert_trade(parent);
                        }
                        if ord.fiat_amount > 0 {
                            trade.fiat_amount = ord.fiat_amount.to_string();
                        }
                        if ord.min_amount.is_some() {
                            trade.min_fiat = ord.min_amount.map(|v| v as f64);
                        }
                        if ord.max_amount.is_some() {
                            trade.max_fiat = ord.max_amount.map(|v| v as f64);
                        }
                        if ord.amount > 0 {
                            trade.sats_amount = Some(ord.amount);
                        }
                    }
                }

                let action_for_side_effects = action.clone();
                let payload_for_notify = payload.clone();
                let (new_status, toasts) = apply_mostro_action_from(
                    &mut trade,
                    action,
                    &payload,
                    unwrapped.sender,
                    &daemon_pk,
                    &my_pk_hex,
                );

                // Emit toasts (surface cleanly whether on a Mostro route or in background).
                let event_age = crate::platform::timestamp::now_secs() as i64
                    - event.created_at.as_secs() as i64;
                if event_age < 120 {
                    if dioxus::core::Runtime::try_current().is_some() {
                        emit_toasts(&toasts);
                    } else {
                        for t in toasts {
                            enqueue_background_toast(t.title, t.body.unwrap_or_default());
                        }
                    }
                }

                // Handle CantDo side effects: clean up unconfirmed placeholders AND
                // unconfirmed pending taker rows from both `TRADES` and `CREATION_LEDGER`
                // when the daemon rejects creation/take asynchronously.
                if action_for_side_effects == MostroAction::CantDo
                    && let Some(MostroPayload::CantDo(Some(reason))) = &payload_for_notify
                {
                    let is_creation_or_take_reject = matches!(
                        reason,
                        CantDoReason::PendingOrderExists
                            | CantDoReason::NotFound
                            | CantDoReason::InvalidAmount
                            | CantDoReason::OutOfRangeSatsAmount
                            | CantDoReason::OutOfRangeFiatAmount
                            | CantDoReason::InvalidFiatCurrency
                            | CantDoReason::InvalidInvoice
                            | CantDoReason::InvalidTradeIndex
                            | CantDoReason::NotAllowedByStatus
                    );
                    let is_unconfirmed_taker_pending = trade.role == TradeRole::Taker
                        && trade.status == TradeStatus::Pending
                        && !crate::stores::mostro::creation_ledger::entries_for_order(
                            &original_order_id,
                        )
                        .iter()
                        .any(|e| e.confirmed);
                    if is_creation_or_take_reject
                        && (trade.is_placeholder() || is_unconfirmed_taker_pending)
                    {
                        if matches!(reason, CantDoReason::InvalidTradeIndex) {
                            crate::stores::mostro::pending_retry::activate();
                            crate::platform::spawn::spawn_forever_catch_unwind(
                                "mostro_session_sync_trade_index",
                                async move {
                                    let _ = request_last_trade_index().await;
                                },
                            );
                        }
                        remove_trade(&original_order_id);
                        crate::stores::mostro::creation_ledger::remove_by_order_id(
                            &original_order_id,
                        );
                        let _ = publish_trades().await;
                        return;
                    }
                    if matches!(reason, CantDoReason::InvalidTradeIndex) {
                        crate::stores::mostro::pending_retry::activate();
                        crate::platform::spawn::spawn_forever_catch_unwind(
                            "mostro_session_sync_trade_index",
                            async move {
                                let _ = request_last_trade_index().await;
                            },
                        );
                    }
                }

                if let Some(ns) = new_status {
                    trade = apply_status_for_action(&trade, ns, &action_for_side_effects);
                }

                let trade_changed = trade.status != old_status || trade != trade_before;
                let viewing_this_trade = ACTIVE_TRADE_VIEW_ID
                    .peek()
                    .as_deref()
                    .is_some_and(|open_id| {
                        open_id == trade.order_id || open_id == original_order_id
                    });

                if trade_changed {
                    if !viewing_this_trade {
                        *TRADE_UNREAD.write() += 1;
                    }
                    log::info!(
                        "mostro session: trade {} status {:?} → {:?}",
                        trade.order_id,
                        old_status,
                        trade.status
                    );
                    let migrated_from_placeholder = original_order_id != trade.order_id
                        && (original_order_id.starts_with("maker-")
                            || original_order_id.starts_with("taker-")
                            || original_order_id.starts_with("range-child-pending-"));
                    if migrated_from_placeholder {
                        remove_trade(&original_order_id);
                        crate::stores::mostro::creation_ledger::remove_by_order_id(
                            &original_order_id,
                        );
                    }
                    if (migrated_from_placeholder
                        || (action_for_side_effects != MostroAction::CantDo
                            && old_status == TradeStatus::Pending))
                        && uuid::Uuid::parse_str(&trade.order_id).is_ok()
                    {
                        crate::stores::mostro::creation_ledger::append(
                            crate::stores::mostro::creation_ledger::CreationLedgerEntry {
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
                    upsert_trade(trade.clone());
                    let _ = publish_trades().await;

                    if action_for_side_effects == MostroAction::PurchaseCompleted {
                        // Automatically claim any paid Cashu mint quote used as buyer payout.
                        #[cfg(feature = "cashu")]
                        {
                            crate::platform::spawn::spawn_forever_catch_unwind(
                                "mostro_cashu_quote_claim",
                                async move {
                                    let (_, minted_sats) =
                                        if let Some(port) = nostrblue_core::lifecycle::mostro_host_port() {
                                            port.cashu_mint_all_pending_quotes().await
                                        } else {
                                            (0, 0)
                                        };
                                    if minted_sats > 0 {
                                        log::info!(
                                            "mostro: auto-claimed {minted_sats} sats from pending Cashu mint quote(s) on PurchaseCompleted"
                                        );
                                    }
                                },
                            );
                        }

                        // Schedule a delayed own-reputation refresh so newly received ratings reflect.
                        if !*crate::stores::mostro::MOSTRO_PRIVACY_MODE.peek() {
                            let rep_session = session;
                            crate::platform::spawn::spawn_forever_catch_unwind(
                                "mostro_rep_refresh",
                                async move {
                                    crate::platform::timer::sleep(std::time::Duration::from_secs(
                                        45,
                                    ))
                                    .await;
                                    if crate::stores::auth_store::session_current(rep_session) {
                                        let _ = crate::stores::mostro::fetch_own_user_info().await;
                                    }
                                },
                            );
                        }
                    }

                    if !viewing_this_trade
                        && crate::stores::ui::p2p_settings::should_notify(&action_for_side_effects)
                        && let Some((title, body)) = notifications::map_action_to_notification(
                            action_for_side_effects.clone(),
                            &trade,
                            payload_for_notify.as_ref(),
                        )
                    {
                        notifications::show_notification(&title, &body);
                    }

                    if trade.status.is_terminal() {
                        waiter::prune_waiters_for_order(&trade.order_id);
                    }

                    // Push inbox notification ONLY when the trade actually changed.
                    if crate::stores::ui::p2p_settings::should_notify(&action_for_side_effects)
                        && let Some(mut n) = notifications::build_notification_at(
                            action_for_side_effects,
                            &trade,
                            payload_for_notify.as_ref(),
                            Some(event.created_at.as_secs() as i64),
                        )
                    {
                        if viewing_this_trade {
                            n.read_at = Some(crate::platform::timestamp::now_secs() as i64);
                        }
                        notification_store::push(n);
                    }
                }
            });
        },
    );

    // Multi-daemon background peer & solver chat listener (`<= 1` REQ/relay)
    // guarded by `ChannelGuard` (4096 outer-ID LRU + 30/min, 60-burst rate limit).
    let chat_guard = use_hook(|| Arc::new(Mutex::new(ChannelGuard::new())));
    let bg_chat_routes_memo = use_memo(move || {
        let _ver = *trade_store::TRADES_LIST_VERSION.read();
        let _keys = MOSTRO_KEYS.read();
        let _cfg = MOSTRO_NODE_CONFIG.read();
        build_background_chat_routes_all_daemons()
    });
    let bg_chat_routes = bg_chat_routes_memo.read().clone();
    let bg_chat_targets = if pool_relays_set.is_empty() {
        Vec::new()
    } else {
        build_multi_daemon_chat_targets(&bg_chat_routes, &pool_relays_set)
    };
    let bg_chat_routes_cb = bg_chat_routes;
    let chat_guard_cb = chat_guard.clone();
    crate::hooks::use_relay_subscription_targets(
        bg_chat_targets,
        None,
        move |event: &nostr::event::Event| {
            if dedup::is_seen(&event.id) {
                return;
            }
            let accepted = match chat_guard_cb.lock() {
                Ok(mut g) => g.accept(event.id),
                Err(_) => true,
            };
            if !accepted {
                log::debug!(
                    "mostro session chat frame throttled/deduped: {}",
                    event.id
                );
                return;
            }
            let Some(candidates) = bg_chat_routes_cb.get(&event.pubkey).cloned() else {
                return;
            };
            let event = event.clone();
            let session = crate::stores::auth_store::session_generation();
            spawn(async move {
                let now_secs = crate::platform::timestamp::now_secs();
                let mut matched = None;
                for route in candidates {
                    if let Ok(decoded) = chat::decode_chat_event_at(
                        &route.shared_key,
                        &route.sign_pubkey,
                        &route.allowed_signers,
                        &event,
                        now_secs,
                    )
                    .await
                    {
                        matched = Some((route, decoded));
                        break;
                    }
                }
                let Some((route, decoded)) = matched else {
                    return;
                };
                if !crate::stores::auth_store::session_current(session) {
                    return;
                }
                dedup::mark_seen(event.id);

                let is_me = decoded.sender == route.my_trade_pubkey;
                let (content, attachments) = chat_log::decode_chat_content(&decoded.content);
                // M3: If a solver DM arrives before `trade.dispute_id` is hydrated,
                // persist under `order-{order_id}` fallback instead of dropping.
                // Once `dispute_id` is known, migrate any early fallback entries cleanly.
                let effective_dispute_id = if route.is_solver {
                    if let Some(ref did) = route.dispute_id {
                        chat_log::migrate_dispute_fallback_key(&route.order_id, did);
                        Some(did.clone())
                    } else {
                        Some(format!("order-{}", route.order_id))
                    }
                } else {
                    None
                };
                let history_key = if route.is_solver {
                    chat_log::ChatHistory::Dispute(effective_dispute_id.clone())
                } else {
                    chat_log::ChatHistory::Trade(route.order_id.clone())
                };
                let mut existing = history_key.load();
                let msg = chat_log::ChatMsg {
                    sender_hex: decoded.sender.to_hex(),
                    content: content.clone(),
                    timestamp: decoded.created_at.as_secs() as i64,
                    is_me,
                    attachments,
                };
                let newly_saved = if !chat_log::ChatMsg::is_in(&existing, &msg) {
                    existing.push(msg);
                    // `history_key.save(...)` already bumps `CHAT_UNREAD_VERSION` once (`M2`),
                    // avoiding redundant 2x/3x re-render storms per incoming message.
                    history_key.save(&existing);
                    true
                } else {
                    false
                };

                // Persist own cross-device echoes BEFORE early-returning on
                // unread counters & OS alerts so open panes immediately reflect
                // messages sent from another device.
                if is_me {
                    return;
                }

                let expected_channel = if route.is_solver {
                    chat_read_state::DISPUTE
                } else {
                    chat_read_state::PEER
                };
                let viewing_this_channel = ACTIVE_TRADE_CHAT_CHANNEL
                    .peek()
                    .as_ref()
                    .is_some_and(|(open_id, ch)| open_id == &route.order_id && *ch == expected_channel);
                if viewing_this_channel {
                    return;
                }

                if newly_saved {
                    if route.is_solver {
                        if let Some(ref did) = effective_dispute_id {
                            chat_read_state::record_incoming_unread(did, chat_read_state::DISPUTE);
                        }
                    } else {
                        chat_read_state::record_incoming_unread(
                            &route.order_id,
                            chat_read_state::PEER,
                        );
                    }
                }

                let action_str = if route.is_solver {
                    "dispute-chat-message"
                } else {
                    "chat-message"
                };
                let title = if route.is_solver {
                    "New dispute message"
                } else {
                    "New trade message"
                };
                let preview: String = content.chars().take(90).collect();
                let body = if preview.is_empty() {
                    "Encrypted attachment received".to_string()
                } else {
                    preview
                };
                let ts = decoded.created_at.as_secs() as i64;
                notification_store::push(notification_store::MostroNotification {
                    id: format!("{action_str}-{}-{}", route.order_id, event.id.to_hex()),
                    order_id: Some(route.order_id.clone()),
                    dispute_id: route.dispute_id.clone(),
                    daemon_pubkey: route.daemon_pubkey.clone(),
                    action_str: action_str.to_string(),
                    title: title.to_string(),
                    body: body.clone(),
                    created_at: ts,
                    read_at: Some(ts),
                });
                if crate::stores::ui::p2p_settings::should_notify(&MostroAction::SendDm) {
                    notifications::show_notification(title, &body);
                }
            });
        },
    );

    // Active daemon live metadata subscriptions (kind 38385 capabilities,
    // kind 38389 health telemetry, kind 30078 d="mostro-rates"), lifted here so
    // exchange rates & health remain live on Hub, Create, Trade Detail, and Node Info.
    let active_meta_targets = {
        let active_cfg = try_get_node_config();
        let active_pk = active_cfg
            .as_ref()
            .and_then(|c| parse_node_pubkey(&c.pubkey).ok());
        match (active_cfg, active_pk) {
            (Some(cfg), Some(pk)) if !pool_relays_set.is_empty() => {
                let relays: Vec<String> = cfg
                    .relays
                    .iter()
                    .filter_map(|r| RelayUrl::parse(r).ok().map(|u| u.to_string()))
                    .filter(|r| pool_relays_set.contains(r))
                    .collect();
                if relays.is_empty() {
                    Vec::new()
                } else {
                    let filters = vec![
                        Filter::new()
                            .kind(Kind::Custom(38385))
                            .author(pk)
                            .identifier(pk.to_hex())
                            .limit(1),
                        health_store::health_filter_for_daemon(pk),
                        Filter::new()
                            .kind(Kind::Custom(30078))
                            .author(pk)
                            .identifier("mostro-rates")
                            .limit(1),
                    ];
                    let mut out: Vec<(String, Vec<Filter>)> = relays
                        .into_iter()
                        .map(|r| (r, filters.clone()))
                        .collect();
                    out.sort_compact_by(|a, b| a.0.cmp(&b.0));
                    out.dedup_by(|a, b| a.0 == b.0);
                    out
                }
            }
            _ => Vec::new(),
        }
    };
    crate::hooks::use_relay_subscription_targets(
        active_meta_targets,
        None,
        move |event: &nostr::event::Event| match event.kind.as_u16() {
            38385 => {
                node_config::update_pow_from_event(event);
            }
            38389 => {
                health_store::ingest_health_event(event);
            }
            30078 => {
                let expected_pk_opt = MOSTRO_NODE_CONFIG
                    .peek()
                    .as_ref()
                    .and_then(|n| parse_node_pubkey(&n.pubkey).ok());
                if let Some(expected_pk) = expected_pk_opt
                    && let Err(e) =
                        crate::services::btc_price::ingest_mostro_rates_event(event, &expected_pk)
                {
                    log::debug!("Mostro rates ingest skipped: {e}");
                }
            }
            _ => {}
        },
    );
}

#[derive(Clone)]
struct BackgroundChatRoute {
    order_id: String,
    dispute_id: Option<String>,
    daemon_pubkey: String,
    relays: Vec<String>,
    my_trade_pubkey: PublicKey,
    sign_pubkey: PublicKey,
    allowed_signers: [PublicKey; 2],
    shared_key: SharedKey,
    is_solver: bool,
}

impl PartialEq for BackgroundChatRoute {
    fn eq(&self, other: &Self) -> bool {
        self.order_id == other.order_id
            && self.dispute_id == other.dispute_id
            && self.daemon_pubkey == other.daemon_pubkey
            && self.relays == other.relays
            && self.my_trade_pubkey == other.my_trade_pubkey
            && self.sign_pubkey == other.sign_pubkey
            && self.allowed_signers == other.allowed_signers
            && self.is_solver == other.is_solver
    }
}

fn build_background_chat_routes_all_daemons() -> HashMap<PublicKey, Vec<BackgroundChatRoute>> {
    let mut map: HashMap<PublicKey, Vec<BackgroundChatRoute>> = HashMap::new();
    let Some(keys) = try_get_mostro_keys() else {
        return map;
    };
    // Deduplicate per-index key derivations within a pass (even with the cached
    // BIP-32 branch key, multiple range/reused entries skip redundant EC math).
    let mut derived_trade_keys: HashMap<Option<u32>, Keys> = HashMap::new();
    for trade in trade_store::monitored_trades_all_daemons() {
        if trade.counterparty_pubkey.is_none() && trade.solver_pubkey.is_none() {
            continue;
        }
        let Ok(resolved) = node_config::resolve_daemon_for_trade(&trade) else {
            continue;
        };
        let key_slot = trade.trade_index.filter(|&idx| idx > 0);
        let tk = if let Some(cached) = derived_trade_keys.get(&key_slot) {
            cached.clone()
        } else {
            let Ok(derived) = keys.get_trade_key_for_trade(trade.trade_index, trade.privacy_mode)
            else {
                continue;
            };
            derived_trade_keys.insert(key_slot, derived.clone());
            derived
        };
        let my_pk = tk.public_key();
        if let Some(ref cp_hex) = trade.counterparty_pubkey
            && let Ok(cp_pk) = PublicKey::from_hex(cp_hex)
            && let Ok(shared) = SharedKey::derive(tk.secret_key(), &cp_pk)
            && let Ok((_, sign)) = shared.chat_keys()
        {
            let sign_pk = sign.public_key();
            map.entry(sign_pk).or_default().push(BackgroundChatRoute {
                order_id: trade.order_id.clone(),
                dispute_id: trade.dispute_id.clone(),
                daemon_pubkey: resolved.pubkey_hex.clone(),
                relays: resolved.config.relays.clone(),
                my_trade_pubkey: my_pk,
                sign_pubkey: sign_pk,
                allowed_signers: [my_pk, cp_pk],
                shared_key: shared,
                is_solver: false,
            });
        }
        if let Some(ref sp_hex) = trade.solver_pubkey
            && let Ok(sp_pk) = PublicKey::from_hex(sp_hex)
            && let Ok(shared) = SharedKey::derive(tk.secret_key(), &sp_pk)
            && let Ok((_, sign)) = shared.chat_keys()
        {
            let sign_pk = sign.public_key();
            map.entry(sign_pk).or_default().push(BackgroundChatRoute {
                order_id: trade.order_id.clone(),
                dispute_id: trade.dispute_id.clone(),
                daemon_pubkey: resolved.pubkey_hex.clone(),
                relays: resolved.config.relays.clone(),
                my_trade_pubkey: my_pk,
                sign_pubkey: sign_pk,
                allowed_signers: [my_pk, sp_pk],
                shared_key: shared,
                is_solver: true,
            });
        }
    }
    map
}

/// Group per-daemon trade pubkeys by canonical relay URL (`<= 1` REQ per relay,
/// each filter chunked to `<= 50` `#p` pubkeys and canonically sorted so
/// `use_relay_subscription_targets` never churns on identical inputs).
pub(crate) fn build_multi_daemon_dm_targets(
    route_map: &HashMap<(PublicKey, PublicKey), Vec<TradeRouteEntry>>,
    daemon_relays: &HashMap<PublicKey, Vec<String>>,
    active_daemon_pk: Option<PublicKey>,
    identity_pk: Option<PublicKey>,
    pool_relays: &BTreeSet<String>,
) -> Vec<(String, Vec<Filter>)> {
    let mut by_daemon: BTreeMap<PublicKey, BTreeSet<PublicKey>> = BTreeMap::new();
    for (daemon_pk, trade_pk) in route_map.keys() {
        by_daemon.entry(*daemon_pk).or_default().insert(*trade_pk);
    }
    if let (Some(dpk), Some(ipk)) = (active_daemon_pk, identity_pk) {
        by_daemon.entry(dpk).or_default().insert(ipk);
    }

    let mut per_relay: BTreeMap<String, Vec<Filter>> = BTreeMap::new();
    for (daemon_pk, pks_set) in by_daemon {
        if pks_set.is_empty() {
            continue;
        }
        let Some(relays) = daemon_relays.get(&daemon_pk) else {
            continue;
        };
        let pks: Vec<PublicKey> = pks_set.into_iter().collect();
        let filters: Vec<Filter> = pks
            .chunks(MAX_PUBKEYS_PER_FILTER)
            .map(|chunk| {
                Filter::new()
                    .kind(Kind::PrivateDirectMessage)
                    .author(daemon_pk)
                    .pubkeys(chunk.iter().copied())
                    .since(crate::stores::mostro::client::live_since_timestamp())
            })
            .collect();
        let mut target_relays: BTreeSet<String> = BTreeSet::new();
        for raw in relays {
            if let Ok(parsed) = RelayUrl::parse(raw) {
                let canon = parsed.to_string();
                if pool_relays.contains(&canon) {
                    target_relays.insert(canon);
                }
            }
        }
        for relay_url in target_relays {
            per_relay
                .entry(relay_url)
                .or_default()
                .extend(filters.clone());
        }
    }
    per_relay.into_iter().collect()
}

fn build_multi_daemon_chat_targets(
    routes: &HashMap<PublicKey, Vec<BackgroundChatRoute>>,
    pool_relays: &BTreeSet<String>,
) -> Vec<(String, Vec<Filter>)> {
    let mut by_relay: BTreeMap<String, BTreeSet<PublicKey>> = BTreeMap::new();
    for (sign_pk, entries) in routes {
        for entry in entries {
            for raw in &entry.relays {
                if let Ok(parsed) = RelayUrl::parse(raw) {
                    let canon = parsed.to_string();
                    if pool_relays.contains(&canon) {
                        by_relay.entry(canon).or_default().insert(*sign_pk);
                    }
                }
            }
        }
    }
    by_relay
        .into_iter()
        .filter_map(|(relay_url, pks_set)| {
            if pks_set.is_empty() {
                return None;
            }
            let pks: Vec<PublicKey> = pks_set.into_iter().collect();
            let filters: Vec<Filter> = pks
                .chunks(MAX_PUBKEYS_PER_FILTER)
                .map(|chunk| {
                    Filter::new()
                        .kind(Kind::PrivateDirectMessage)
                        .authors(chunk.iter().copied())
                        .since(crate::stores::mostro::client::live_since_timestamp())
                })
                .collect();
            Some((relay_url, filters))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_daemon_dm_targets_deduplicates_shared_relay_into_single_target() {
        let daemon_a = Keys::generate().public_key();
        let daemon_b = Keys::generate().public_key();
        let trade_1 = Keys::generate().public_key();
        let trade_2 = Keys::generate().public_key();

        let mut route_map: HashMap<(PublicKey, PublicKey), Vec<TradeRouteEntry>> = HashMap::new();
        route_map.insert(
            (daemon_a, trade_1),
            vec![TradeRouteEntry {
                trade_index: 1,
                order_id: "ord-1".to_string(),
                privacy_mode: false,
                last_request_id: None,
            }],
        );
        route_map.insert(
            (daemon_b, trade_2),
            vec![TradeRouteEntry {
                trade_index: 2,
                order_id: "ord-2".to_string(),
                privacy_mode: false,
                last_request_id: None,
            }],
        );

        let shared_relay = "wss://relay.mostro.network/".to_string();
        let only_b = "wss://relay-b.example.com/".to_string();
        let mut daemon_relays = HashMap::new();
        daemon_relays.insert(daemon_a, vec![shared_relay.clone()]);
        daemon_relays.insert(daemon_b, vec![shared_relay.clone(), only_b.clone()]);
        let pool: BTreeSet<String> = [shared_relay.clone(), only_b.clone()].into_iter().collect();

        let targets = build_multi_daemon_dm_targets(&route_map, &daemon_relays, None, None, &pool);
        // Exactly 2 relay entries: shared_relay gets 2 daemon-scoped filters in ONE REQ,
        // only_b gets 1 filter.
        assert_eq!(targets.len(), 2);
        let shared = targets.iter().find(|(u, _)| u == &shared_relay).unwrap();
        assert_eq!(shared.1.len(), 2);
        let b_only = targets.iter().find(|(u, _)| u == &only_b).unwrap();
        assert_eq!(b_only.1.len(), 1);
    }
}
