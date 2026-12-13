//! Admin/solver dispute detail page.
//!
//! `/p2p/admin/dispute/:dispute_id` — full solver workflow:
//! 1. Auto-sends AdminTakeDispute to claim the dispute.
//! 2. Receives AdminTookDispute with SolverDisputeInfo.
//! 3. Renders dispute info + two chat panels (buyer, seller).
//! 4. Action buttons: Settle / Cancel with optional bond slash.

use crate::components::{ChatFlavor, EncryptedChat};
use crate::hooks::use_mostro_chat_channel;
use crate::stores::mostro::chat_log::ChatHistory;
use crate::components::mostro::admin::bond_slash_picker::BondSlashPicker;
use crate::components::ClientInitializing;
use crate::routes::Route;
use crate::stores::mostro::{
    admin_keys, client as mostro_client, dispute_store, flow,
    node_config, parse_node_pubkey,
};
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use mostro_core::prelude;
use nostr::prelude::*;
use std::time::Duration;

use mostro_core::chat::SharedKey;

#[component]
pub fn MostroAdminDisputeDetail(dispute_id: String) -> Element {
    let nav = navigator();

    if !*crate::stores::nostr_client::CLIENT_INITIALIZED.read() {
        return rsx! {
            div { class: "min-h-screen p-4 max-w-3xl mx-auto", ClientInitializing {} }
        };
    }

    let admin = match admin_keys::try_get() {
        Some(a) => a,
        None => {
            return rsx! {
                div { class: "min-h-screen p-4 max-w-3xl mx-auto flex items-center justify-center",
                    div { class: "text-center space-y-4",
                        h3 { class: "text-lg font-medium", "Admin keys not loaded" }
                        button {
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg text-sm",
                            onclick: move |_| { let _ = nav.push(Route::SettingsMostro {}); },
                            "Go to Settings"
                        }
                    }
                }
            };
        }
    };

    let mut solver_info: Signal<Option<prelude::SolverDisputeInfo>> = use_signal(|| None);
    let mut taking: Signal<bool> = use_signal(|| false);
    let mut error: Signal<Option<String>> = use_signal(|| None);
    let mut show_slash_picker: Signal<Option<bool>> = use_signal(|| None);
    let mut action_busy: Signal<bool> = use_signal(|| false);

    let node = match node_config::try_get() {
        Some(n) => n,
        None => return rsx! { div { class: "p-8 text-center text-muted-foreground", "Daemon not configured." } },
    };
    let node_pk = match parse_node_pubkey(&node.pubkey) {
        Ok(p) => p,
        Err(e) => return rsx! { div { class: "p-8 text-center text-red-500", "{e}" } },
    };

    // Clone data out of signals for derivation (avoids lifetime issues).
    let info_snapshot = solver_info.read().clone();
    let admin_pubkey_hex = admin.keys.public_key().to_hex();
    let admin_secret = admin.keys.secret_key().clone();

    let buyer_shared = info_snapshot.as_ref()
        .and_then(|s| s.buyer_pubkey.as_ref())
        .and_then(|pk| PublicKey::from_hex(pk).ok())
        .and_then(|cp| SharedKey::derive(&admin_secret, &cp).ok());

    let seller_shared = info_snapshot.as_ref()
        .and_then(|s| s.seller_pubkey.as_ref())
        .and_then(|pk| PublicKey::from_hex(pk).ok())
        .and_then(|cp| SharedKey::derive(&admin_secret, &cp).ok());

    let admin_pk_for_sub = admin_pubkey_hex.clone();
    let admin_keys_for_sub = admin.keys.clone();
    let node_for_take = node.clone();
    let did_for_take = dispute_id.clone();

    // A chat with the buyer and one with the seller, from the solver's
    // identity. Not kept: the solver follows each dispute while it is open.
    let buyer_chat = use_mostro_chat_channel(
        Some(admin.keys.clone()),
        buyer_shared.clone(),
        info_snapshot.as_ref().and_then(|s| s.buyer_pubkey.clone()),
        admin_pubkey_hex.clone(),
        node.relays.clone(),
        ChatHistory::NotSaved,
        false,
    );
    let seller_chat = use_mostro_chat_channel(
        Some(admin.keys.clone()),
        seller_shared.clone(),
        info_snapshot.as_ref().and_then(|s| s.seller_pubkey.clone()),
        admin_pubkey_hex.clone(),
        node.relays.clone(),
        ChatHistory::NotSaved,
        false,
    );

    // AdminTakeDispute: auto-send once.
    {
        let admin_keys_for_future = admin_keys_for_sub.clone();
        use_future(move || {
            let did = did_for_take.clone();
            let keys = admin_keys_for_future.clone();
            let node = node_for_take.clone();
            let node_pk = node_pk;
            async move {
                if solver_info.read().is_some() || *taking.read() {
                    return;
                }
                if let Some(existing) = dispute_store::find_by_id(&did) {
                    if existing.status != dispute_store::DisputeStatus::Initiated {
                        return;
                    }
                }
                *taking.write() = true;
                let dispute_uuid = match uuid::Uuid::parse_str(&did) {
                    Ok(u) => u,
                    Err(e) => {
                        *error.write() = Some(format!("Invalid dispute ID: {e}"));
                        *taking.write() = false;
                        return;
                    }
                };
                let message = prelude::Message::new_dispute(
                    Some(dispute_uuid),
                    Some(flow::next_request_id()),
                    None,
                    prelude::Action::AdminTakeDispute,
                    None,
                );
                let pow = mostro_client::resolve_effective_pow(&node, node_pk).await;
                if let Err(e) = mostro_client::send_mostro_message(
                    &message, &keys, &keys, node_pk, &node.relays, pow,
                ).await {
                    *error.write() = Some(format!("Failed to take dispute: {e}"));
                }
                *taking.write() = false;
            }
        });
    }

    // Live subscription for admin responses (AdminTookDispute, AdminSettled,
    // etc.) Phase 2d: transport-aware — v1 daemons → kind 1059, v2 daemons →
    // kind 14 with `authors=[daemon]` pin. The admin pubkey is the recipient
    // (p-tag), same role as a trade pubkey.
    {
        // admin_pk_for_sub is the admin/solver pubkey hex; parse it once for
        // the transport-aware filter (recipient p-tag). Admin pubkeys are
        // generated locally so this always parses; if it ever doesn't, we
        // pass `None` (skip the live sub — hook must be called
        // unconditionally per rules of hooks; admin actions still flow via
        // page polling).
        let admin_pk_parsed = PublicKey::from_hex(&admin_pk_for_sub)
            .or_else(|_| PublicKey::from_bech32(&admin_pk_for_sub));
        let filter: Option<nostr::filter::Filter> = admin_pk_parsed
            .ok()
            .map(|pk| mostro_client::active_trade_filter(&[pk]));
        let keys_for_cb = admin_keys_for_sub.clone();
        crate::hooks::use_relay_subscription(
            filter,
            move |event: &nostr::event::Event| {
                let event = event.clone();
                let keys = keys_for_cb.clone();
                spawn(async move {
                    if crate::stores::mostro::dedup::is_seen(&event.id) { return; }
                    crate::stores::mostro::dedup::mark_seen(event.id);
                    if let Ok(Some(u)) = mostro_client::unwrap_mostro_response(&event, &keys).await {
                        let action = u.message.inner_action().unwrap_or(prelude::Action::CantDo);
                        let payload = u.message.get_inner_message_kind().payload.clone();
                        match action {
                            prelude::Action::AdminTookDispute => {
                                if let Some(prelude::Payload::Dispute(_, Some(info))) = payload {
                                    *solver_info.write() = Some(info);
                                    *taking.write() = false;
                                    let toast = consume_toast();
                                    toast.info("Dispute taken".into(),
                                        ToastOptions::new().duration(Duration::from_secs(3)));
                                }
                            }
                            prelude::Action::AdminSettled | prelude::Action::AdminCanceled => {
                                let label = if action == prelude::Action::AdminSettled { "Settled" } else { "Canceled" };
                                let toast = consume_toast();
                                toast.info(format!("Dispute {label}"),
                                    ToastOptions::new().duration(Duration::from_secs(5)));
                                *action_busy.write() = false;
                            }
                            // Bug #3 fix: after AdminSettled, the daemon's
                            // `do_payment` step may fail to pay the buyer's
                            // invoice, emitting `PaymentFailed`. Without this
                            // listener, the solver sees "Settled" and clears
                            // `action_busy`, never learning the payout failed.
                            // The status transition itself is handled by
                            // `apply_mostro_action` (AdminSettled → Settled
                            // non-terminal, then PaymentFailed → PaymentFailed).
                            prelude::Action::PaymentFailed => {
                                if let Some(prelude::Payload::PaymentFailed(info)) = &payload {
                                    let toast = consume_toast();
                                    toast.warning(
                                        "Payout failed".into(),
                                        ToastOptions::new()
                                            .description(format!(
                                                "Buyer invoice payment failed (attempt {}). \
                                                 Daemon will retry in {}s.",
                                                info.payment_attempts,
                                                info.payment_retries_interval
                                            ))
                                            .duration(Duration::from_secs(8)),
                                    );
                                }
                            }
                            prelude::Action::CantDo => {
                                if let Some(prelude::Payload::CantDo(Some(reason))) = payload {
                                    *error.write() = Some(
                                        crate::stores::mostro::cant_do_message(&reason));
                                }
                                *action_busy.write() = false;
                            }
                            _ => {}
                        }
                    }
                });
            },
        );
    }

    // Action handlers
    let on_settle = move |_| { *show_slash_picker.write() = Some(true); };
    let on_cancel = move |_| { *show_slash_picker.write() = Some(false); };

    let on_slash_confirm = {
        let admin_keys_clone = admin.keys.clone();
        let did = dispute_id.clone();
        let node_clone = node.clone();
        move |(slash_seller, slash_buyer): (bool, bool)| {
            let is_settle = show_slash_picker.read().unwrap_or(true);
            *show_slash_picker.write() = None;
            *action_busy.write() = true;
            let keys = admin_keys_clone.clone();
            let dispute_id = did.clone();
            let node_relays = node_clone.relays.clone();
            let node_for_pow = node_clone.clone();
            spawn(async move {
                let dispute_uuid = match uuid::Uuid::parse_str(&dispute_id) {
                    Ok(u) => u,
                    Err(e) => { *error.write() = Some(format!("Invalid dispute ID: {e}")); *action_busy.write() = false; return; }
                };
                let payload = if slash_seller || slash_buyer {
                    Some(prelude::Payload::BondResolution(prelude::BondResolution { slash_seller, slash_buyer }))
                } else { None };
                let action = if is_settle { prelude::Action::AdminSettle } else { prelude::Action::AdminCancel };
                let message = prelude::Message::new_dispute(
                    Some(dispute_uuid), Some(flow::next_request_id()), None, action, payload,
                );
                let pow = mostro_client::resolve_effective_pow(&node_for_pow, node_pk).await;
                if let Err(e) = mostro_client::send_mostro_message(
                    &message, &keys, &keys, node_pk, &node_relays, pow,
                ).await {
                    *error.write() = Some(format!("Send failed: {e}"));
                    *action_busy.write() = false;
                }
            });
        }
    };

    let info = solver_info.read().clone();

    rsx! {
        div { class: "min-h-screen p-4 max-w-3xl mx-auto space-y-4",
            div { class: "flex items-center gap-3",
                button {
                    class: "p-2 hover:bg-accent rounded-lg",
                    onclick: move |_| { let _ = nav.push(Route::MostroAdminDisputes {}); },
                    crate::components::icons::ArrowLeftIcon { class: "w-5 h-5".to_string() }
                }
                h1 { class: "text-xl font-bold", "Dispute Detail" }
            }

            if let Some(ref err) = *error.read() {
                div { class: "p-3 bg-red-500/10 border border-red-500/20 rounded-lg",
                    p { class: "text-sm text-red-500", "{err}" }
                }
            }

            if *taking.read() {
                div { class: "p-4 text-center",
                    span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin" }
                    p { class: "text-sm text-muted-foreground mt-2", "Taking dispute…" }
                }
            }

            if let Some(ref s) = info {
                div { class: "p-4 bg-card border border-border rounded-lg space-y-3",
                    h3 { class: "text-sm font-semibold", "Dispute Info" }
                    div { class: "grid grid-cols-2 gap-2 text-sm",
                        div { span { class: "text-muted-foreground", "Order: " } span { class: "font-mono text-xs", "{s.id}" } }
                        div { span { class: "text-muted-foreground", "Kind: " } span { class: "font-medium", "{s.kind}" } }
                        div { span { class: "text-muted-foreground", "Amount: " } span { class: "font-medium", "{s.amount} sats" } }
                        div { span { class: "text-muted-foreground", "Fiat: " } span { class: "font-medium", "{s.fiat_amount}" } }
                        div { span { class: "text-muted-foreground", "Premium: " } span { class: "font-medium", "{s.premium}%" } }
                        div { span { class: "text-muted-foreground", "Payment: " } span { class: "font-medium", "{s.payment_method}" } }
                    }
                    if let Some(ref bp) = s.buyer_pubkey {
                        div { span { class: "text-xs text-muted-foreground", "Buyer: " } span { class: "text-xs font-mono", "{bp}" } }
                    }
                    if let Some(ref sp) = s.seller_pubkey {
                        div { span { class: "text-xs text-muted-foreground", "Seller: " } span { class: "text-xs font-mono", "{sp}" } }
                    }
                    if let Some(ref hash) = s.hash {
                        div { span { class: "text-xs text-muted-foreground", "Hash: " } span { class: "text-xs font-mono", "{hash}" } }
                    }
                }

                if !*action_busy.read() {
                    div { class: "flex gap-2",
                        button {
                            class: "flex-1 px-4 py-2 bg-green-600 text-white rounded-lg text-sm font-medium",
                            onclick: on_settle,
                            "Settle (Pay Buyer)"
                        }
                        button {
                            class: "flex-1 px-4 py-2 bg-red-600 text-white rounded-lg text-sm font-medium",
                            onclick: on_cancel,
                            "Cancel (Refund Seller)"
                        }
                    }
                } else {
                    div { class: "flex justify-center py-2",
                        span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin text-muted-foreground" }
                    }
                }

                if buyer_shared.is_some() {
                    EncryptedChat {
                        flavor: ChatFlavor::Dispute,
                        messages: buyer_chat.messages.read().clone(),
                        locked: false,
                        on_send: buyer_chat.send,
                        on_upload_file: buyer_chat.upload_file,
                    }
                }
                if seller_shared.is_some() {
                    div { class: "mt-4",
                        EncryptedChat {
                            flavor: ChatFlavor::Dispute,
                            messages: seller_chat.messages.read().clone(),
                            locked: false,
                            on_send: seller_chat.send,
                            on_upload_file: seller_chat.upload_file,
                        }
                    }
                }
            } else if !*taking.read() {
                div { class: "p-8 text-center text-muted-foreground", "Waiting for dispute data from daemon…" }
            }
        }

        if let Some(is_settle) = *show_slash_picker.read() {
            BondSlashPicker {
                show: true,
                is_settle: is_settle,
                on_confirm: on_slash_confirm,
                on_cancel: move |_| *show_slash_picker.write() = None,
            }
        }
    }
}
