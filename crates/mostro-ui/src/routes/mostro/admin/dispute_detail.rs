//! Admin/solver dispute detail page.
//!
//! `/mostro/admin/dispute/:dispute_id` — solver workflow:
//! 1. Explicitly take/claim a dispute (no accidental auto-claim on page open).
//! 2. Receives `AdminTookDispute` with `SolverDisputeInfo`.
//! 3. Queries live daemon ground truth via `AdminOrderInfo` (`mostro-core 0.18.0`).
//! 4. Renders clearly labeled Buyer Chat & Seller Chat with E2E attachment decryption.
//! 5. Action buttons: Settle / Cancel with optional bond slash.

use crate::components::icons::{AlertTriangleIcon, LockIcon, RefreshIcon};
use crate::components::mostro::admin::bond_slash_picker::{
    BondSlashPicker, FinalizationCheckState,
};
use crate::components::mostro::admin::{ObserverChatPanel, SerberoTranscriptPanel};
use crate::components::{ChatFlavor, ClientInitializing, CopyButton, EncryptedChat};
use crate::hooks::use_mostro_chat_channel;
use crate::routes::mostro::header::MostroHeader;
use crate::stores::mostro::chat_log::ChatHistory;
use crate::stores::mostro::{
    admin_keys, client as mostro_client, dispute_store, flow, node_config, parse_node_pubkey,
    solver_dms,
};
use crate::utils::format::{format_npub_short, format_sats_with_separator};
use dioxus::prelude::*;
use nostrblue_mostro::order_info_audit::{
    audit_order_info, human_bond_kind, human_bond_role, human_bond_state, human_hold_invoice_state,
    human_payout_failure_reason, human_payout_state, WarningLevel,
};
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use mostro_core::chat::SharedKey;
use mostro_core::prelude;
use nostr::prelude::*;
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum MobileSolverChatTab {
    Buyer,
    Seller,
    Observer,
}

#[derive(Clone, Debug, PartialEq)]
struct FinalizationOrderCheck {
    order_id: uuid::Uuid,
    seq: u64,
    state: FinalizationCheckState,
}

#[derive(Clone)]
struct MemoSharedKey {
    cache_key: String,
    shared: SharedKey,
}

impl PartialEq for MemoSharedKey {
    fn eq(&self, other: &Self) -> bool {
        self.cache_key == other.cache_key
    }
}

#[component]
pub fn MostroAdminDisputeDetail(dispute_id: String) -> Element {
    let nav = navigator();
    let toast = consume_toast();
    let client_initialized = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();

    // All hooks MUST run unconditionally above any early return (Rules of Hooks).
    use_effect(move || {
        admin_keys::init();
        solver_dms::init_from_cache();
    });

    let mut solver_info: Signal<Option<prelude::SolverDisputeInfo>> =
        use_signal(|| solver_dms::get_solver_dispute_info(&dispute_id));
    let mut live_order_info: Signal<Option<prelude::OrderInfo>> = use_signal(|| None);
    let mut order_info_busy: Signal<bool> = use_signal(|| false);
    let mut order_info_req_id: Signal<Option<u64>> = use_signal(|| None);
    let mut finalization_check: Signal<Option<FinalizationOrderCheck>> = use_signal(|| None);
    let mut finalization_seq: Signal<u64> = use_signal(|| 0);
    let mut manual_order_id_input: Signal<String> = use_signal(String::new);
    let mut taking: Signal<bool> = use_signal(|| false);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut show_slash_picker: Signal<Option<bool>> = use_signal(|| None);
    let mut action_busy: Signal<bool> = use_signal(|| false);
    let mut pending_req_id: Signal<Option<u64>> = use_signal(|| None);
    let mut auto_queried_order: Signal<Option<uuid::Uuid>> = use_signal(|| None);
    let mut mobile_chat_tab: Signal<MobileSolverChatTab> =
        use_signal(|| MobileSolverChatTab::Buyer);

    // Reset page-local state & rehydrate persisted solver info when navigating between disputes.
    let mut last_dispute_id = use_signal(|| dispute_id.clone());
    use_effect(use_reactive!(|dispute_id| {
        if *last_dispute_id.peek() != dispute_id {
            last_dispute_id.set(dispute_id.clone());
            solver_info.set(solver_dms::get_solver_dispute_info(&dispute_id));
            live_order_info.set(None);
            auto_queried_order.set(None);
            order_info_req_id.set(None);
            finalization_check.set(None);
            error.set(None);
            taking.set(false);
            action_busy.set(false);
            order_info_busy.set(false);
            pending_req_id.set(None);
            show_slash_picker.set(None);
            mobile_chat_tab.set(MobileSolverChatTab::Buyer);
        }
    }));

    // Keep local `solver_info` hydrated reactively when `dispute_id` or `SOLVER_DISPUTE_INFO_MAP` changes.
    use_effect(use_reactive!(|dispute_id| {
        let cached = solver_dms::get_solver_dispute_info(&dispute_id);
        if solver_info.peek().is_none()
            && let Some(info) = cached
        {
            solver_info.set(Some(info));
        }
    }));

    let admin = admin_keys::try_get();
    let node = node_config::try_get();
    let node_pk_res = node
        .as_ref()
        .map(|n| parse_node_pubkey(&n.pubkey));
    let node_relays: Vec<String> = node
        .as_ref()
        .map(|n| n.relays.clone())
        .unwrap_or_default();

    let info_snapshot = solver_info.read().clone();
    let admin_keys_opt = admin.as_ref().map(|a| a.keys.clone());
    let admin_pubkey_hex = admin_keys_opt
        .as_ref()
        .map(|k| k.public_key().to_hex())
        .unwrap_or_default();

    // Memoize ECDH shared-key derivation so we don't recompute secp256k1 on every render.
    let buyer_pk_hex = info_snapshot
        .as_ref()
        .and_then(|s| s.buyer_pubkey.clone());
    let seller_pk_hex = info_snapshot
        .as_ref()
        .and_then(|s| s.seller_pubkey.clone());

    let buyer_shared = {
        let admin_keys_opt = admin_keys_opt.clone();
        let buyer_pk_hex = buyer_pk_hex.clone();
        use_memo(use_reactive!(|(admin_keys_opt, buyer_pk_hex)| {
            let keys = admin_keys_opt?;
            let pk_hex = buyer_pk_hex?;
            let cp = PublicKey::from_hex(&pk_hex).ok()?;
            let shared = SharedKey::derive(keys.secret_key(), &cp).ok()?;
            Some(MemoSharedKey {
                cache_key: format!("{}:{pk_hex}", keys.public_key().to_hex()),
                shared,
            })
        }))
    };

    let seller_shared = {
        let admin_keys_opt = admin_keys_opt.clone();
        let seller_pk_hex = seller_pk_hex.clone();
        use_memo(use_reactive!(|(admin_keys_opt, seller_pk_hex)| {
            let keys = admin_keys_opt?;
            let pk_hex = seller_pk_hex?;
            let cp = PublicKey::from_hex(&pk_hex).ok()?;
            let shared = SharedKey::derive(keys.secret_key(), &cp).ok()?;
            Some(MemoSharedKey {
                cache_key: format!("{}:{pk_hex}", keys.public_key().to_hex()),
                shared,
            })
        }))
    };

    let buyer_shared_val = buyer_shared.read().as_ref().map(|m| m.shared.clone());
    let seller_shared_val = seller_shared.read().as_ref().map(|m| m.shared.clone());

    let buyer_chat = use_mostro_chat_channel(
        admin_keys_opt.clone(),
        buyer_shared_val.clone(),
        buyer_pk_hex.clone(),
        admin_pubkey_hex.clone(),
        node_relays.clone(),
        ChatHistory::Dispute(Some(format!("solver-buyer-{dispute_id}"))),
        false,
    );
    let seller_chat = use_mostro_chat_channel(
        admin_keys_opt.clone(),
        seller_shared_val.clone(),
        seller_pk_hex.clone(),
        admin_pubkey_hex.clone(),
        node_relays.clone(),
        ChatHistory::Dispute(Some(format!("solver-seller-{dispute_id}"))),
        false,
    );

    // M5: Keep live Serbero / trusted dispute assistant DMs streaming while
    // viewing `/mostro/admin/dispute/:id` directly (not only on `/mostro/admin/disputes`).
    {
        let trusted = solver_dms::trusted_assistant_pubkeys();
        let serbero_filter = if client_initialized && !trusted.is_empty() {
            admin_keys_opt.as_ref().map(|k| {
                nostrblue_mostro::solver_dm::solver_dm_filter(&trusted, k.public_key())
                    .since(crate::stores::mostro::client::live_since_timestamp())
            })
        } else {
            None
        };
        let akeys_cb = admin_keys_opt.clone();
        let trusted_cb = trusted;
        crate::hooks::use_relay_subscription_to(
            serbero_filter,
            None,
            node_relays.clone(),
            move |event: &nostr::event::Event| {
                if let Some(ref keys) = akeys_cb {
                    let now = crate::platform::timestamp::now_secs() as i64;
                    if let Some(dm) = nostrblue_mostro::solver_dm::parse_solver_dm(
                        event,
                        keys,
                        &trusted_cb,
                        now,
                    ) {
                        solver_dms::upsert_solver_dm(dm, true);
                    }
                }
            },
        );
    }

    // Targeted live subscription on the daemon's own relays for admin responses
    // (AdminTookDispute, AdminOrderInfo, AdminSettled, AdminCanceled, PaymentFailed, CantDo).
    {
        let admin_pk_parsed = if client_initialized {
            admin_keys_opt.as_ref().map(|k| k.public_key())
        } else {
            None
        };
        let filter: Option<nostr::filter::Filter> =
            admin_pk_parsed.map(|pk| mostro_client::active_trade_filter(&[pk]));
        let keys_for_cb = admin_keys_opt.clone();
        let current_did_for_cb = dispute_id.clone();
        let daemon_pk_for_cb = node_pk_res
            .as_ref()
            .and_then(|r| r.as_ref().ok().copied());
        crate::hooks::use_relay_subscription_to(
            filter,
            None,
            node_relays.clone(),
            move |event: &nostr::event::Event| {
                let Some(keys) = keys_for_cb.clone() else {
                    return;
                };
                let event = event.clone();
                let current_did = current_did_for_cb.clone();
                let daemon_pk_opt = daemon_pk_for_cb;
                spawn(async move {
                    if crate::stores::mostro::dedup::is_seen(&event.id) {
                        return;
                    }
                    let Ok(Some(u)) = mostro_client::unwrap_mostro_response(&event, &keys).await
                    else {
                        return;
                    };
                    // Mark seen ONLY AFTER signature/decryption succeeds (post-verify dedup).
                    crate::stores::mostro::dedup::mark_seen(event.id);
                    // When admin key == daemon key (daemon owner), our own outbound
                    // v2 requests carry a signature (`signature.is_some()`), while
                    // daemon replies are unsigned (`signature.is_none()`).
                    if daemon_pk_opt.is_some_and(|dpk| dpk == keys.public_key())
                        && u.signature.is_some()
                    {
                        return;
                    }
                    if !u.message.verify() {
                        log::warn!("mostro admin: dropping unverified message on dispute {current_did}");
                        return;
                    }
                    let inner = u.message.get_inner_message_kind();
                    let action = u.message.inner_action().unwrap_or(prelude::Action::CantDo);
                    let payload = inner.payload.clone();
                    let current_order_id = solver_info.peek().as_ref().map(|i| i.id);
                    let matches_current_req = inner.request_id.is_some()
                        && inner.request_id == *pending_req_id.peek();
                    let matches_order_info_req = inner.request_id.is_some()
                        && inner.request_id == *order_info_req_id.peek();
                    let matches_current_id = inner.id.is_some_and(|id| {
                        id.to_string().eq_ignore_ascii_case(&current_did)
                            || current_order_id == Some(id)
                    });
                    match action {
                        prelude::Action::AdminTookDispute => {
                            if let Some(prelude::Payload::Dispute(did_uuid, Some(info))) = payload {
                                let did_str = did_uuid.to_string();
                                solver_dms::save_solver_dispute_info(did_str.clone(), info.clone());
                                if did_str.eq_ignore_ascii_case(&current_did) {
                                    *solver_info.write() = Some(info);
                                    *taking.write() = false;
                                    *pending_req_id.write() = None;
                                    *error.write() = None;
                                    toast.info(
                                        "Dispute taken".into(),
                                        ToastOptions::new().duration(Duration::from_secs(3)),
                                    );
                                }
                            }
                        }
                        prelude::Action::AdminOrderInfo => {
                            if let Some(prelude::Payload::OrderInfo(info)) = payload {
                                let expected_oid = finalization_check
                                    .peek()
                                    .as_ref()
                                    .map(|c| c.order_id)
                                    .or(current_order_id);
                                let id_ok = expected_oid.is_none_or(|exp| exp == info.id);
                                if id_ok && (matches_order_info_req || current_order_id == Some(info.id)) {
                                    *live_order_info.write() = Some(info.clone());
                                    *order_info_busy.write() = false;
                                    if matches_order_info_req {
                                        *order_info_req_id.write() = None;
                                    }
                                    let cur_check = finalization_check.peek().clone();
                                    if let Some(cur) = cur_check
                                        && cur.order_id == info.id
                                    {
                                        *finalization_check.write() = Some(FinalizationOrderCheck {
                                            order_id: cur.order_id,
                                            seq: cur.seq,
                                            state: FinalizationCheckState::Ready(Box::new(info)),
                                        });
                                    }
                                    *error.write() = None;
                                    toast.info(
                                        "Live order state refreshed".into(),
                                        ToastOptions::new().duration(Duration::from_secs(2)),
                                    );
                                }
                            }
                        }
                        prelude::Action::AdminSettled | prelude::Action::AdminCanceled => {
                            if matches_current_req || matches_current_id {
                                let label = if action == prelude::Action::AdminSettled {
                                    dispute_store::mark_admin_settled(&current_did);
                                    "Settled"
                                } else {
                                    dispute_store::mark_admin_canceled(&current_did);
                                    "Canceled"
                                };
                                toast.info(
                                    format!("Dispute {label}"),
                                    ToastOptions::new().duration(Duration::from_secs(5)),
                                );
                                *action_busy.write() = false;
                                *pending_req_id.write() = None;
                            }
                        }
                        prelude::Action::CooperativeCancelAccepted | prelude::Action::Released => {
                            if matches_current_id {
                                if action == prelude::Action::Released {
                                    dispute_store::mark_auto_closed_by_release(&current_did);
                                } else {
                                    dispute_store::mark_auto_closed_by_cancel(&current_did);
                                }
                                toast.info(
                                    "Dispute closed by parties".into(),
                                    ToastOptions::new()
                                        .description(
                                            "The trade parties resolved or cooperatively canceled this order."
                                                .to_string(),
                                        )
                                        .duration(Duration::from_secs(5)),
                                );
                                *action_busy.write() = false;
                            }
                        }
                        prelude::Action::PaymentFailed => {
                            if (matches_current_req || matches_current_id)
                                && let Some(prelude::Payload::PaymentFailed(info)) = &payload
                            {
                                let guidance = info
                                    .reason
                                    .as_ref()
                                    .map(|r| mostro_client::payment_failed_reason_guidance(*r))
                                    .unwrap_or("Daemon will retry automatically.");
                                toast.warning(
                                    "Payout failed".into(),
                                    ToastOptions::new()
                                        .description(format!(
                                            "Buyer invoice payment failed (attempt {}, retry in {}s). {guidance}",
                                            info.payment_attempts,
                                            info.payment_retries_interval
                                        ))
                                        .duration(Duration::from_secs(8)),
                                );
                            }
                        }
                        prelude::Action::CantDo
                            if matches_current_req
                                || matches_order_info_req
                                || matches_current_id
                                || inner.id.is_none() =>
                        {
                            let msg = if let Some(prelude::Payload::CantDo(Some(reason))) = payload
                            {
                                crate::stores::mostro::cant_do_message(&reason)
                            } else {
                                "Daemon rejected request.".to_string()
                            };
                            if matches_order_info_req {
                                *order_info_busy.write() = false;
                                *order_info_req_id.write() = None;
                                let cur_check = finalization_check.peek().clone();
                                if let Some(cur) = cur_check {
                                    *finalization_check.write() = Some(FinalizationOrderCheck {
                                        order_id: cur.order_id,
                                        seq: cur.seq,
                                        state: FinalizationCheckState::Failed(msg.clone()),
                                    });
                                }
                            } else {
                                *taking.write() = false;
                                *action_busy.write() = false;
                                *pending_req_id.write() = None;
                            }
                            *error.write() = Some(msg);
                        }
                        _ => {}
                    }
                });
            },
        );
    }

    // Auto-query live daemon ground truth (`Action::AdminOrderInfo`) once when
    // `solver_info`, `admin_keys`, and daemon config are all ready so cold-start
    // direct visits to `/mostro/admin/disputes/:id` hydrate automatically (`H20`).
    {
        let order_uuid_opt = info_snapshot.as_ref().map(|s| s.id);
        let keys_opt = admin_keys_opt.clone();
        let admin_keys_loaded_dep = keys_opt.is_some();
        let node_opt = node.clone();
        let daemon_pk_hex_dep = node_opt.as_ref().map(|n| n.pubkey.clone());
        let node_pk_opt = node_pk_res
            .as_ref()
            .and_then(|r| r.as_ref().ok().copied());
        use_effect(use_reactive!(
            |(
                client_initialized,
                order_uuid_opt,
                admin_keys_loaded_dep,
                daemon_pk_hex_dep
            )| {
                let _ = (admin_keys_loaded_dep, daemon_pk_hex_dep);
                if !client_initialized {
                    return;
                }
                let Some(order_uuid) = order_uuid_opt else {
                    return;
                };
                if *auto_queried_order.peek() == Some(order_uuid) || live_order_info.peek().is_some()
                {
                    return;
                }
                let (Some(keys), Some(node), Some(node_pk)) =
                    (keys_opt.clone(), node_opt.clone(), node_pk_opt)
                else {
                    return;
                };
            auto_queried_order.set(Some(order_uuid));
            let seq = finalization_seq.peek().wrapping_add(1);
            finalization_seq.set(seq);
            finalization_check.set(Some(FinalizationOrderCheck {
                order_id: order_uuid,
                seq,
                state: FinalizationCheckState::Loading,
            }));
            order_info_busy.set(true);
            spawn(async move {
                mostro_client::ensure_node_relays_connected().await;
                let message = flow::admin_order_info(order_uuid);
                let req_id = message.get_inner_message_kind().request_id;
                let pow = mostro_client::resolve_effective_pow_for_action(
                    &node,
                    node_pk,
                    &prelude::Action::AdminOrderInfo,
                )
                .await;
                order_info_req_id.set(req_id);
                if let Err(e) = mostro_client::send_mostro_message(
                    &message,
                    &keys,
                    &keys,
                    node_pk,
                    &node.relays,
                    pow,
                )
                .await
                {
                    if *finalization_seq.peek() == seq {
                        order_info_busy.set(false);
                        order_info_req_id.set(None);
                        finalization_check.set(Some(FinalizationOrderCheck {
                            order_id: order_uuid,
                            seq,
                            state: FinalizationCheckState::Failed(format!("Send failed: {e}")),
                        }));
                    }
                    return;
                }
                crate::platform::timer::sleep(Duration::from_secs(12)).await;
                if *order_info_busy.peek()
                    && *order_info_req_id.peek() == req_id
                    && *finalization_seq.peek() == seq
                {
                    order_info_busy.set(false);
                    order_info_req_id.set(None);
                    finalization_check.set(Some(FinalizationOrderCheck {
                        order_id: order_uuid,
                        seq,
                        state: FinalizationCheckState::Failed(
                            "Timed out waiting for live order state (12s).".to_string(),
                        ),
                    }));
                }
            });
        }));
    }

    if !client_initialized {
        return rsx! {
            div { class: "bg-background",
                MostroHeader {
                    back_to: Some(crate::route_paths::mostro_admin_disputes().into()),
                    title: Some("Dispute Resolution".to_string()),
                }
                div { class: "max-w-4xl mx-auto px-4 py-6 pt-[var(--shell-warning-dock-height,0px)] lg:pt-6", ClientInitializing {} }
            }
        };
    }

    let Some(admin) = admin else {
        return rsx! {
            div { class: "bg-background",
                MostroHeader {
                    back_to: Some(crate::route_paths::mostro_admin_disputes().into()),
                    title: Some("Dispute Resolution".to_string()),
                }
                div { class: "max-w-3xl mx-auto px-4 py-12 pt-[var(--shell-warning-dock-height,0px)] lg:pt-12",
                    div { class: "p-8 rounded-2xl border border-border bg-card text-center space-y-4",
                        div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-primary",
                            LockIcon { class: "w-6 h-6".to_string() }
                        }
                        h3 { class: "text-lg font-semibold", "Solver keys not loaded" }
                        p { class: "text-sm text-muted-foreground",
                            "Load your solver key in Settings → Mostro to view or mediate disputes."
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl text-sm font-medium cursor-pointer",
                            onclick: move |_| { let _ = nav.push(crate::route_paths::settings_mostro()); },
                            "Go to Mostro Settings"
                        }
                    }
                }
            }
        };
    };

    let Some(node) = node else {
        return rsx! {
            div { class: "bg-background",
                MostroHeader {
                    back_to: Some(crate::route_paths::mostro_admin_disputes().into()),
                    title: Some("Dispute Resolution".to_string()),
                }
                div { class: "max-w-3xl mx-auto px-4 py-12 text-center text-muted-foreground",
                    "Mostro daemon not configured."
                }
            }
        };
    };
    let node_pk = match node_pk_res {
        Some(Ok(p)) => p,
        Some(Err(e)) => {
            return rsx! {
                div { class: "bg-background",
                    MostroHeader {
                        back_to: Some(crate::route_paths::mostro_admin_disputes().into()),
                        title: Some("Dispute Resolution".to_string()),
                    }
                    div { class: "max-w-3xl mx-auto px-4 py-12 text-center text-destructive",
                        "{e}"
                    }
                }
            };
        }
        None => {
            return rsx! {
                div { class: "bg-background",
                    MostroHeader {
                        back_to: Some(crate::route_paths::mostro_admin_disputes().into()),
                        title: Some("Dispute Resolution".to_string()),
                    }
                    div { class: "max-w-3xl mx-auto px-4 py-12 text-center text-muted-foreground",
                        "Mostro daemon not configured."
                    }
                }
            };
        }
    };

    let existing_dispute = dispute_store::find_by_id(&dispute_id);
    let dispute_is_closed = existing_dispute.as_ref().is_some_and(|d| {
        matches!(
            d.status,
            dispute_store::DisputeStatus::Settled
                | dispute_store::DisputeStatus::SellerRefunded
                | dispute_store::DisputeStatus::Released
                | dispute_store::DisputeStatus::CooperativelyCanceled
        )
    });

    // Explicit Take Dispute action (never fires automatically on mount), with 15s timeout guard.
    let on_take_dispute = {
        let keys = admin.keys.clone();
        let did = dispute_id.clone();
        let node = node.clone();
        move |_| {
            if *taking.read() || dispute_is_closed {
                return;
            }
            *taking.write() = true;
            *error.write() = None;
            let keys = keys.clone();
            let did = did.clone();
            let node = node.clone();
            spawn(async move {
                mostro_client::ensure_node_relays_connected().await;
                let dispute_uuid = match uuid::Uuid::parse_str(&did) {
                    Ok(u) => u,
                    Err(e) => {
                        *error.write() = Some(format!("Invalid dispute ID: {e}"));
                        *taking.write() = false;
                        return;
                    }
                };
                let req_id = flow::next_request_id();
                *pending_req_id.write() = Some(req_id);
                let message = prelude::Message::new_dispute(
                    Some(dispute_uuid),
                    Some(req_id),
                    None,
                    prelude::Action::AdminTakeDispute,
                    None,
                );
                let pow = mostro_client::resolve_effective_pow_for_action(
                    &node,
                    node_pk,
                    &prelude::Action::AdminTakeDispute,
                )
                .await;
                if let Err(e) = mostro_client::send_mostro_message(
                    &message,
                    &keys,
                    &keys,
                    node_pk,
                    &node.relays,
                    pow,
                )
                .await
                {
                    *error.write() = Some(format!("Failed to take dispute: {e}"));
                    *taking.write() = false;
                    *pending_req_id.write() = None;
                    return;
                }
                crate::platform::timer::sleep(Duration::from_secs(15)).await;
                if *taking.peek() && *pending_req_id.peek() == Some(req_id) {
                    *taking.write() = false;
                    *pending_req_id.write() = None;
                    *error.write() = Some(
                        "Timed out waiting for daemon confirmation to take dispute (15s).".to_string(),
                    );
                }
            });
        }
    };

    // Query live daemon ground truth via `Action::AdminOrderInfo` using a
    // dedicated `order_info_req_id` + monotonic `finalization_seq` drop guard.
    let on_refresh_order_info = {
        let keys = admin.keys.clone();
        let node = node.clone();
        move |target_order_id: Option<uuid::Uuid>| {
            let order_uuid = target_order_id.or_else(|| {
                let raw = manual_order_id_input.read().trim().to_string();
                uuid::Uuid::parse_str(&raw).ok()
            });
            let Some(order_uuid) = order_uuid else {
                *error.write() = Some("Enter a valid order UUID to query live order state.".to_string());
                return;
            };
            let seq = finalization_seq.peek().wrapping_add(1);
            finalization_seq.set(seq);
            finalization_check.set(Some(FinalizationOrderCheck {
                order_id: order_uuid,
                seq,
                state: FinalizationCheckState::Loading,
            }));
            *order_info_busy.write() = true;
            *error.write() = None;
            let keys = keys.clone();
            let node = node.clone();
            spawn(async move {
                mostro_client::ensure_node_relays_connected().await;
                let message = flow::admin_order_info(order_uuid);
                let req_id = message.get_inner_message_kind().request_id;
                let pow = mostro_client::resolve_effective_pow_for_action(
                    &node,
                    node_pk,
                    &prelude::Action::AdminOrderInfo,
                )
                .await;
                *order_info_req_id.write() = req_id;
                if let Err(e) = mostro_client::send_mostro_message(
                    &message,
                    &keys,
                    &keys,
                    node_pk,
                    &node.relays,
                    pow,
                )
                .await
                {
                    if *finalization_seq.peek() == seq {
                        let msg = format!("Failed to query order info: {e}");
                        *error.write() = Some(msg.clone());
                        *order_info_busy.write() = false;
                        *order_info_req_id.write() = None;
                        finalization_check.set(Some(FinalizationOrderCheck {
                            order_id: order_uuid,
                            seq,
                            state: FinalizationCheckState::Failed(msg),
                        }));
                    }
                    return;
                }
                crate::platform::timer::sleep(Duration::from_secs(15)).await;
                if *order_info_busy.peek()
                    && *order_info_req_id.peek() == req_id
                    && *finalization_seq.peek() == seq
                {
                    let msg = "Timed out waiting for live order state from daemon (15s).".to_string();
                    *order_info_busy.write() = false;
                    *order_info_req_id.write() = None;
                    *error.write() = Some(msg.clone());
                    finalization_check.set(Some(FinalizationOrderCheck {
                        order_id: order_uuid,
                        seq,
                        state: FinalizationCheckState::Failed(msg),
                    }));
                }
            });
        }
    };

    let on_settle = {
        let mut refresh_for_settle = on_refresh_order_info.clone();
        move |_| {
            if let Some(oid) = solver_info.peek().as_ref().map(|i| i.id) {
                refresh_for_settle(Some(oid));
            }
            *show_slash_picker.write() = Some(true);
        }
    };
    let on_cancel = {
        let mut refresh_for_cancel = on_refresh_order_info.clone();
        move |_| {
            if let Some(oid) = solver_info.peek().as_ref().map(|i| i.id) {
                refresh_for_cancel(Some(oid));
            }
            *show_slash_picker.write() = Some(false);
        }
    };

    let on_slash_confirm = {
        let admin_keys_clone = admin.keys.clone();
        let node_clone = node.clone();
        move |(slash_seller, slash_buyer): (bool, bool)| {
            let is_settle = show_slash_picker.read().unwrap_or(true);
            *show_slash_picker.write() = None;
            // Per `mostro/src/app/admin_settle.rs:49` and `admin_cancel.rs:70`,
            // the daemon calls `get_order(&msg, pool)` expecting the ORDER UUID
            // (`solver_info.id`), NOT the dispute UUID!
            let Some(order_uuid) = solver_info.read().as_ref().map(|i| i.id) else {
                *error.write() = Some(
                    "Order ID unavailable — take the dispute or refresh live order state first."
                        .to_string(),
                );
                return;
            };
            *action_busy.write() = true;
            let keys = admin_keys_clone.clone();
            let node_relays = node_clone.relays.clone();
            let node_for_pow = node_clone.clone();
            spawn(async move {
                mostro_client::ensure_node_relays_connected().await;
                let payload = if slash_seller || slash_buyer {
                    Some(prelude::Payload::BondResolution(prelude::BondResolution {
                        slash_seller,
                        slash_buyer,
                    }))
                } else {
                    None
                };
                let action = if is_settle {
                    prelude::Action::AdminSettle
                } else {
                    prelude::Action::AdminCancel
                };
                let req_id = flow::next_request_id();
                *pending_req_id.write() = Some(req_id);
                let message = prelude::Message::new_dispute(
                    Some(order_uuid),
                    Some(req_id),
                    None,
                    action.clone(),
                    payload,
                );
                let pow = mostro_client::resolve_effective_pow_for_action(
                    &node_for_pow,
                    node_pk,
                    &action,
                )
                .await;
                if let Err(e) = mostro_client::send_mostro_message(
                    &message,
                    &keys,
                    &keys,
                    node_pk,
                    &node_relays,
                    pow,
                )
                .await
                {
                    *error.write() = Some(format!("Send failed: {e}"));
                    *action_busy.write() = false;
                    *pending_req_id.write() = None;
                    return;
                }
                crate::platform::timer::sleep(Duration::from_secs(15)).await;
                if *action_busy.peek() && *pending_req_id.peek() == Some(req_id) {
                    *action_busy.write() = false;
                    *pending_req_id.write() = None;
                    *error.write() = Some(
                        "Timed out waiting for daemon settlement/cancellation confirmation (15s)."
                            .to_string(),
                    );
                }
            });
        }
    };

    let info = solver_info.read().clone();
    let order_info = live_order_info.read().clone();
    let check_state_for_picker = finalization_check
        .read()
        .as_ref()
        .map(|c| c.state.clone())
        .or_else(|| {
            order_info
                .as_ref()
                .map(|oi| FinalizationCheckState::Ready(Box::new(oi.clone())))
        });
    let buyer_key_hex = buyer_shared_val.as_ref().map(|sk| sk.to_hex());
    let seller_key_hex = seller_shared_val.as_ref().map(|sk| sk.to_hex());
    let live_fiat_code = order_info
        .as_ref()
        .map(|oi| oi.fiat_code.clone())
        .unwrap_or_default();

    let short_did = nostrblue_protocol::format::truncate_mid(&dispute_id, 8, 4, "…");
    let header_status_extra = existing_dispute.as_ref().map(|d| {
        let label = d.status.label();
        rsx! {
            span { class: "text-xs font-medium px-2.5 py-1 rounded-full bg-muted text-foreground border border-border",
                "{label}"
            }
        }
    });
    let buyer_msg_count = buyer_chat.messages.read().len();
    let seller_msg_count = seller_chat.messages.read().len();

    rsx! {
        div { class: "bg-background",
            MostroHeader {
                back_to: Some(crate::route_paths::mostro_admin_disputes().into()),
                title: Some("Dispute Resolution".to_string()),
                subtitle: Some(short_did),
                right_extra: header_status_extra,
            }

            div { class: "max-w-5xl mx-auto px-3 sm:px-4 py-4 pt-[var(--shell-warning-dock-height,0px)] lg:pt-4 space-y-4",

            if let Some(ref err) = *error.read() {
                div { class: "p-3.5 bg-destructive/10 border border-destructive/25 rounded-2xl",
                    p { class: "text-sm text-destructive", "{err}" }
                }
            }

            SerberoTranscriptPanel { dispute_id: dispute_id.clone() }

            // Explicit Take Dispute card (when solver hasn't claimed/loaded details yet)
            if info.is_none() {
                div { class: "p-5 bg-card border border-border rounded-2xl space-y-3",
                    h2 { class: "text-base font-semibold", "Claim or Inspect Dispute" }
                    p { class: "text-sm text-muted-foreground",
                        "Taking a dispute assigns it to your solver key and asks the daemon for buyer/seller chat keys and order details."
                    }
                    div { class: "flex items-center gap-2 flex-wrap",
                        button {
                            r#type: "button",
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl text-sm font-medium disabled:opacity-50 cursor-pointer",
                            disabled: *taking.read() || dispute_is_closed,
                            onclick: on_take_dispute,
                            if dispute_is_closed {
                                "Dispute Already Closed"
                            } else if *taking.read() {
                                "Claiming Dispute…"
                            } else if existing_dispute.as_ref().is_some_and(|d| d.status == dispute_store::DisputeStatus::InProgress) {
                                "Take Over Dispute"
                            } else {
                                "Take Dispute"
                            }
                        }
                    }
                    div { class: "pt-3 border-t border-border/60 space-y-2",
                        p { class: "text-xs font-medium text-muted-foreground",
                            "Or inspect live daemon order state by Order UUID without claiming:"
                        }
                        div { class: "flex gap-2",
                            input {
                                class: "flex-1 px-3 py-1.5 border border-border rounded-lg bg-background text-xs font-mono",
                                r#type: "text",
                                placeholder: "Order UUID (optional)",
                                value: "{manual_order_id_input}",
                                oninput: move |e| manual_order_id_input.set(e.value()),
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 border border-border rounded-lg text-xs font-medium hover:bg-accent disabled:opacity-50 cursor-pointer",
                                disabled: *order_info_busy.read() || manual_order_id_input.read().trim().is_empty(),
                                onclick: {
                                    let mut on_refresh = on_refresh_order_info.clone();
                                    move |_| on_refresh(None)
                                },
                                if *order_info_busy.read() { "Querying…" } else { "Inspect Order" }
                            }
                        }
                    }
                }
            }

            if let Some(ref s) = info {
                {
                    let short_order = nostrblue_protocol::format::truncate_mid(&s.id.to_string(), 8, 4, "…");
                    let fiat_display = if live_fiat_code.is_empty() {
                        format!("{}", s.fiat_amount)
                    } else {
                        format!("{} {}", s.fiat_amount, live_fiat_code)
                    };
                    rsx! {
                        div { class: "p-4 sm:p-5 bg-card border border-border rounded-2xl space-y-3",
                            div { class: "flex items-center justify-between gap-2 flex-wrap",
                                h3 { class: "text-sm font-semibold", "Dispute Order Details" }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 border border-border rounded-xl text-xs font-medium hover:bg-accent disabled:opacity-50 cursor-pointer",
                                    disabled: *order_info_busy.read(),
                                    onclick: {
                                        let mut on_refresh = on_refresh_order_info.clone();
                                        let order_uuid = s.id;
                                        move |_| on_refresh(Some(order_uuid))
                                    },
                                    RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                    if *order_info_busy.read() { "Refreshing…" } else { "Refresh Live Order State" }
                                }
                            }
                            div { class: "grid grid-cols-2 sm:grid-cols-3 gap-2.5 text-xs tabular-nums",
                                div {
                                    span { class: "text-muted-foreground block", "Order" }
                                    div { class: "flex items-center gap-1.5 mt-0.5",
                                        span { class: "font-mono font-medium", "{short_order}" }
                                        CopyButton {
                                            value: s.id.to_string(),
                                            class: "px-1.5 py-0.5 border border-border rounded text-[10px]".to_string(),
                                        }
                                    }
                                }
                                div {
                                    span { class: "text-muted-foreground block", "Kind" }
                                    span { class: "font-medium capitalize mt-0.5 block", "{s.kind}" }
                                }
                                div {
                                    span { class: "text-muted-foreground block", "Amount" }
                                    span { class: "font-medium mt-0.5 block", "{format_sats_with_separator(s.amount.max(0) as u64)} sats" }
                                }
                                div {
                                    span { class: "text-muted-foreground block", "Fiat" }
                                    span { class: "font-medium mt-0.5 block", "{fiat_display}" }
                                }
                                div {
                                    span { class: "text-muted-foreground block", "Premium" }
                                    span { class: "font-medium mt-0.5 block", "{s.premium}%" }
                                }
                                div {
                                    span { class: "text-muted-foreground block", "Payment" }
                                    span { class: "font-medium mt-0.5 block truncate", "{s.payment_method}" }
                                }
                            }
                            div { class: "pt-2 border-t border-border/60 flex flex-wrap gap-3 text-xs",
                                if let Some(ref bp) = s.buyer_pubkey {
                                    div { class: "inline-flex items-center gap-1.5",
                                        span { class: "text-muted-foreground", "Buyer:" }
                                        code { class: "font-mono text-foreground", "{format_npub_short(bp)}" }
                                        CopyButton {
                                            value: bp.clone(),
                                            class: "px-1.5 py-0.5 border border-border rounded text-[10px]".to_string(),
                                        }
                                    }
                                }
                                if let Some(ref sp) = s.seller_pubkey {
                                    div { class: "inline-flex items-center gap-1.5",
                                        span { class: "text-muted-foreground", "Seller:" }
                                        code { class: "font-mono text-foreground", "{format_npub_short(sp)}" }
                                        CopyButton {
                                            value: sp.clone(),
                                            class: "px-1.5 py-0.5 border border-border rounded text-[10px]".to_string(),
                                        }
                                    }
                                }
                                if let Some(ref hash) = s.hash {
                                    div { class: "inline-flex items-center gap-1.5",
                                        span { class: "text-muted-foreground", "Hold hash:" }
                                        code { class: "font-mono text-foreground",
                                            "{nostrblue_protocol::format::truncate_mid(hash, 8, 6, \"…\")}"
                                        }
                                        CopyButton {
                                            value: hash.clone(),
                                            class: "px-1.5 py-0.5 border border-border rounded text-[10px]".to_string(),
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if dispute_is_closed {
                    div { class: "p-3 rounded-xl bg-muted/50 border border-border text-xs text-muted-foreground",
                        "This dispute is already closed — settlement and cancellation actions are disabled."
                    }
                } else if !*action_busy.read() {
                    div { class: "flex gap-2",
                        button {
                            r#type: "button",
                            class: "flex-1 px-4 py-2.5 bg-emerald-600 hover:bg-emerald-700 text-white rounded-xl text-sm font-semibold transition cursor-pointer",
                            onclick: on_settle,
                            "Settle (Pay Buyer)"
                        }
                        button {
                            r#type: "button",
                            class: "flex-1 px-4 py-2.5 bg-destructive hover:bg-destructive/90 text-destructive-foreground rounded-xl text-sm font-semibold transition cursor-pointer",
                            onclick: on_cancel,
                            "Cancel (Refund Seller)"
                        }
                    }
                } else {
                    div { class: "flex justify-center py-2",
                        span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin text-muted-foreground" }
                    }
                }
            }

            // Live ground-truth `OrderInfo` card + 7-rule contradiction audit
            if let Some(ref oi) = order_info {
                {
                    let warnings = audit_order_info(oi);
                    let hold_label = oi
                        .hold_invoice
                        .as_ref()
                        .map(|hi| human_hold_invoice_state(hi.state))
                        .unwrap_or("None");
                    let payout_label = match &oi.payout {
                        Some(p) => match p.failure_reason {
                            Some(r) => format!(
                                "{} ({})",
                                human_payout_state(p.state),
                                human_payout_failure_reason(r)
                            ),
                            None => human_payout_state(p.state).to_string(),
                        },
                        None => {
                            if oi.failed_payment {
                                format!("Failed ({} attempts)", oi.payment_attempts)
                            } else {
                                "None".to_string()
                            }
                        }
                    };
                    rsx! {
                        div { class: "p-4 sm:p-5 bg-card border border-primary/30 rounded-2xl space-y-3",
                            div { class: "flex items-center justify-between gap-2",
                                h3 { class: "text-sm font-semibold", "Live Daemon Order State" }
                                span { class: "text-xs font-mono px-2 py-0.5 rounded-full bg-primary/10 text-primary",
                                    "{oi.status}"
                                }
                            }
                            if !warnings.is_empty() {
                                div { class: "space-y-2",
                                    for w in warnings.iter() {
                                        {
                                            let cls = match w.level {
                                                WarningLevel::Danger => {
                                                    "p-2.5 rounded-xl border border-destructive/40 bg-destructive/10 text-destructive text-xs space-y-0.5"
                                                }
                                                WarningLevel::Caution => {
                                                    "p-2.5 rounded-xl border border-amber-500/40 bg-amber-500/10 text-amber-800 dark:text-amber-300 text-xs space-y-0.5"
                                                }
                                                WarningLevel::Note => {
                                                    "p-2.5 rounded-xl border border-border bg-muted/40 text-muted-foreground text-xs space-y-0.5"
                                                }
                                            };
                                            rsx! {
                                                div { key: "{w.code}", class: "{cls}",
                                                    div { class: "flex items-center gap-1.5 font-semibold",
                                                        AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                        span { "{w.headline}" }
                                                    }
                                                    p { class: "opacity-90", "{w.detail}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            div { class: "grid grid-cols-2 sm:grid-cols-3 gap-2 text-xs tabular-nums",
                                div { span { class: "text-muted-foreground", "Amount: " } span { class: "font-medium", "{format_sats_with_separator(oi.amount.max(0) as u64)} sats" } }
                                div { span { class: "text-muted-foreground", "Fee: " } span { class: "font-medium", "{format_sats_with_separator(oi.fee.max(0) as u64)} sats (routing {oi.routing_fee})" } }
                                div { span { class: "text-muted-foreground", "Fiat: " } span { class: "font-medium", "{oi.fiat_amount} {oi.fiat_code}" } }
                                div {
                                    span { class: "text-muted-foreground", "Hold invoice: " }
                                    span { class: "font-medium capitalize", "{hold_label}" }
                                }
                                div {
                                    span { class: "text-muted-foreground", "Payout: " }
                                    span { class: "font-medium capitalize", "{payout_label}" }
                                }
                                if let Some(ref ce) = oi.cashu_escrow {
                                    div {
                                        span { class: "text-muted-foreground", "Cashu escrow: " }
                                        span { class: "font-medium",
                                            if ce.locked_at.is_some() { "Locked" } else { "Unlocked" }
                                        }
                                    }
                                }
                            }
                            if !oi.bonds.is_empty() {
                                div { class: "pt-2 border-t border-border/60 space-y-1",
                                    p { class: "text-xs font-semibold text-muted-foreground uppercase", "Bonds" }
                                    for (idx, bond) in oi.bonds.iter().enumerate() {
                                        div {
                                            key: "bond-{idx}",
                                            class: "flex items-center justify-between text-xs tabular-nums",
                                            span { class: "font-medium", "{human_bond_role(bond.role)} ({human_bond_kind(bond.kind)})" }
                                            span { "{format_sats_with_separator(bond.amount.max(0) as u64)} sats — {human_bond_state(bond.state)}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Mobile Buyer Chat | Seller Chat | Observer tab switcher (< 1024px)
            if info.is_some() {
                div { class: "lg:hidden flex rounded-xl border border-border overflow-hidden text-xs bg-card",
                    button {
                        r#type: "button",
                        class: if *mobile_chat_tab.read() == MobileSolverChatTab::Buyer {
                            "flex-1 py-2 font-semibold bg-primary text-primary-foreground cursor-pointer"
                        } else {
                            "flex-1 py-2 text-muted-foreground hover:text-foreground cursor-pointer"
                        },
                        onclick: move |_| mobile_chat_tab.set(MobileSolverChatTab::Buyer),
                        "Buyer ({buyer_msg_count})"
                    }
                    button {
                        r#type: "button",
                        class: if *mobile_chat_tab.read() == MobileSolverChatTab::Seller {
                            "flex-1 py-2 font-semibold bg-primary text-primary-foreground border-l border-border cursor-pointer"
                        } else {
                            "flex-1 py-2 text-muted-foreground hover:text-foreground border-l border-border cursor-pointer"
                        },
                        onclick: move |_| mobile_chat_tab.set(MobileSolverChatTab::Seller),
                        "Seller ({seller_msg_count})"
                    }
                    button {
                        r#type: "button",
                        class: if *mobile_chat_tab.read() == MobileSolverChatTab::Observer {
                            "flex-1 py-2 font-semibold bg-primary text-primary-foreground border-l border-border cursor-pointer"
                        } else {
                            "flex-1 py-2 text-muted-foreground hover:text-foreground border-l border-border cursor-pointer"
                        },
                        onclick: move |_| mobile_chat_tab.set(MobileSolverChatTab::Observer),
                        "Observer"
                    }
                }

                // Side-by-side Buyer & Seller encrypted chats on desktop, tabbed on mobile
                div { class: "grid grid-cols-1 lg:grid-cols-2 gap-4",
                    if buyer_shared_val.is_some() {
                        div {
                            class: if *mobile_chat_tab.read() == MobileSolverChatTab::Buyer {
                                "block"
                            } else {
                                "hidden lg:block"
                            },
                            EncryptedChat {
                                flavor: ChatFlavor::Dispute,
                                peer_role_override: Some(crate::components::encrypted_chat::ChatSenderRole::Buyer),
                                title_override: Some("Buyer Chat".to_string()),
                                header_badge: Some("E2E Encrypted".to_string()),
                                room_key: Some(format!("solver-buyer-{dispute_id}")),
                                messages: buyer_chat.messages.read().clone(),
                                locked: false,
                                on_send: buyer_chat.send,
                                on_upload_file: buyer_chat.upload_file,
                                shared_key_hex: buyer_key_hex,
                                uploading: *buyer_chat.uploading.read(),
                                upload_error: buyer_chat.upload_error.read().clone(),
                                has_pending_attachment: *buyer_chat.has_pending_attachment.read(),
                                on_retry_attachment: Some(buyer_chat.retry_pending_attachment),
                            }
                        }
                    }
                    if seller_shared_val.is_some() {
                        div {
                            class: if *mobile_chat_tab.read() == MobileSolverChatTab::Seller {
                                "block"
                            } else {
                                "hidden lg:block"
                            },
                            EncryptedChat {
                                flavor: ChatFlavor::Dispute,
                                peer_role_override: Some(crate::components::encrypted_chat::ChatSenderRole::Seller),
                                title_override: Some("Seller Chat".to_string()),
                                header_badge: Some("E2E Encrypted".to_string()),
                                room_key: Some(format!("solver-seller-{dispute_id}")),
                                messages: seller_chat.messages.read().clone(),
                                locked: false,
                                on_send: seller_chat.send,
                                on_upload_file: seller_chat.upload_file,
                                shared_key_hex: seller_key_hex,
                                uploading: *seller_chat.uploading.read(),
                                upload_error: seller_chat.upload_error.read().clone(),
                                has_pending_attachment: *seller_chat.has_pending_attachment.read(),
                                on_retry_attachment: Some(seller_chat.retry_pending_attachment),
                            }
                        }
                    }
                }
            }

            // Phase 12.4: Read-only Scruple On-Chain Verifier for XSL disputes
            {
                let is_xsl_dispute = order_info
                    .as_ref()
                    .is_some_and(|oi| nostrblue_mostro::scruple::is_scruple_currency(&oi.fiat_code))
                    || info.as_ref().is_some_and(|s| {
                        s.payment_method.to_ascii_lowercase().contains("scruple")
                    });
                if is_xsl_dispute {
                    let expected_xsl = order_info
                        .as_ref()
                        .map(|oi| oi.fiat_amount.max(0) as u64)
                        .or_else(|| info.as_ref().map(|s| s.fiat_amount.max(0) as u64))
                        .unwrap_or(0);
                    let buyer_msgs = buyer_chat.messages.read();
                    let seller_msgs = seller_chat.messages.read();
                    let all_texts: Vec<&str> = buyer_msgs
                        .iter()
                        .chain(seller_msgs.iter())
                        .map(|m| m.content.as_str())
                        .collect();
                    let hints = nostrblue_mostro::scruple::extract_scruple_chat_hints(&all_texts);
                    let detected_addresses: Vec<String> =
                        hints.addresses.into_iter().map(|a| a.bech32m).collect();
                    rsx! {
                        crate::components::mostro::scruple_settlement_panel::ScrupleSolverVerifier {
                            key: "{dispute_id}",
                            expected_xsl,
                            detected_addresses,
                            detected_txids: hints.txids,
                        }
                    }
                } else {
                    rsx! {}
                }
            }

            // Shared-Key Chat Observer Mode (auto-detects keys shared in buyer/seller chat)
            {
                let mut detected_keys: Vec<(String, String)> = Vec::new();
                for msg in buyer_chat.messages.read().iter() {
                    if let Some(k) = nostrblue_mostro::observer::extract_observer_shared_key(&msg.content)
                        && !detected_keys.iter().any(|(_, existing)| existing == &k)
                    {
                        detected_keys.push(("Buyer".to_string(), k));
                    }
                }
                for msg in seller_chat.messages.read().iter() {
                    if let Some(k) = nostrblue_mostro::observer::extract_observer_shared_key(&msg.content)
                        && !detected_keys.iter().any(|(_, existing)| existing == &k)
                    {
                        detected_keys.push(("Seller".to_string(), k));
                    }
                }
                let observer_visibility = if info.is_none() || *mobile_chat_tab.read() == MobileSolverChatTab::Observer {
                    "block"
                } else {
                    "hidden lg:block"
                };
                rsx! {
                    div { class: "{observer_visibility}",
                        ObserverChatPanel {
                            dispute_id: dispute_id.clone(),
                            buyer_pubkey: buyer_pk_hex.clone(),
                            seller_pubkey: seller_pk_hex.clone(),
                            relays: node_relays.clone(),
                            detected_keys,
                        }
                    }
                }
            }
            }
        }

        if let Some(is_settle) = *show_slash_picker.read() {
            BondSlashPicker {
                show: true,
                is_settle: is_settle,
                order_check: check_state_for_picker,
                on_confirm: on_slash_confirm,
                on_cancel: move |_| *show_slash_picker.write() = None,
            }
        }
    }
}
