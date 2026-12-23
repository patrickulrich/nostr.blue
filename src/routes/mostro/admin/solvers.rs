//! Admin/solver management page.
//!
//! `/mostro/admin/solvers` — register new dispute solvers with the Mostro
//! daemon. Requires the daemon's admin key to be loaded.
//!
//! Sends `Action::AdminAddSolver` with `Payload::TextMessage("npub[:permission]")`
//! per `mostro/src/app/admin_add_solver.rs:12-44`.

use crate::components::icons::LockIcon;
use crate::components::ClientInitializing;
use crate::routes::mostro::header::MostroHeader;
use crate::routes::Route;
use crate::stores::mostro::{
    admin_add_solver, admin_keys, cant_do_message, ensure_node_relays_connected,
    resolve_effective_pow_for_action, send_mostro_message, try_get_node_config,
    unwrap_mostro_response, SolverPermission,
};
use crate::stores::subscription_manager::{ReqWatcher, SubTarget};
use dioxus::prelude::*;
use mostro_core::prelude::{Action as MostroAction, Payload as MostroPayload};
use nostr::nips::nip19::ToBech32;
use nostr::prelude::*;
use std::time::Duration;

/// Register a new dispute solver on the Mostro daemon.
#[component]
pub fn MostroAdminSolvers() -> Element {
    let nav = navigator();
    let mut npub_input = use_signal(String::new);
    let mut read_only = use_signal(|| false);
    let mut sending = use_signal(|| false);
    let mut error_msg = use_signal::<Option<String>>(|| None);
    let mut success_msg = use_signal::<Option<String>>(|| None);

    use_effect(move || {
        admin_keys::init();
    });

    let admin_keys_loaded = admin_keys::try_get().is_some();

    if !*crate::stores::nostr_client::CLIENT_INITIALIZED.read() {
        return rsx! {
            div { class: "min-h-screen bg-background pb-24",
                MostroHeader {
                    back_to: Some(Route::MostroAdminDisputes {}),
                    title: Some("Add Dispute Solver".to_string()),
                }
                div { class: "max-w-3xl mx-auto px-4 py-6",
                    ClientInitializing {}
                }
            }
        };
    }

    if !admin_keys_loaded {
        return rsx! {
            div { class: "min-h-screen bg-background pb-24",
                MostroHeader {
                    back_to: Some(Route::MostroAdminDisputes {}),
                    title: Some("Add Dispute Solver".to_string()),
                }
                div { class: "max-w-3xl mx-auto px-4 py-12",
                    div { class: "p-8 rounded-2xl border border-border bg-card text-center space-y-4",
                        div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-primary",
                            LockIcon { class: "w-6 h-6".to_string() }
                        }
                        h3 { class: "text-lg font-semibold", "Admin Keys Required" }
                        p { class: "text-sm text-muted-foreground",
                            "Configure your daemon admin nsec in Settings → Mostro to register dispute solvers."
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl text-sm font-medium cursor-pointer",
                            onclick: move |_| { let _ = nav.push(Route::SettingsMostro {}); },
                            "Go to Mostro Settings"
                        }
                    }
                }
            }
        };
    }

    let on_submit = move |_| {
        let raw_input = npub_input.read().trim().to_string();
        if raw_input.is_empty() {
            error_msg.set(Some("Enter a solver npub or hex pubkey".to_string()));
            return;
        }
        // `mostro/src/app/admin_add_solver.rs:67` strictly parses bech32 `npub1...`.
        let parsed_pk = match PublicKey::parse(&raw_input) {
            Ok(pk) => pk,
            Err(_) => {
                error_msg.set(Some(
                    "Invalid public key — enter a valid npub1... or 64-char hex pubkey."
                        .to_string(),
                ));
                return;
            }
        };
        let npub = match parsed_pk.to_bech32() {
            Ok(b) => b,
            Err(e) => {
                error_msg.set(Some(format!("Failed to encode npub: {e}")));
                return;
            }
        };
        let permission = if *read_only.read() {
            SolverPermission::ReadOnly
        } else {
            SolverPermission::ReadWrite
        };

        let admin_keys = match admin_keys::try_get() {
            Some(k) => k,
            None => {
                error_msg.set(Some("Admin keys not loaded".to_string()));
                return;
            }
        };
        let node = match try_get_node_config() {
            Some(n) => n,
            None => {
                error_msg.set(Some("No daemon configured".to_string()));
                return;
            }
        };
        let node_pk = match PublicKey::from_hex(&node.pubkey)
            .or_else(|_| PublicKey::from_bech32(&node.pubkey))
        {
            Ok(pk) => pk,
            Err(e) => {
                error_msg.set(Some(format!("Invalid daemon pubkey: {e}")));
                return;
            }
        };
        let keys = admin_keys.keys.clone();

        sending.set(true);
        error_msg.set(None);
        success_msg.set(None);

        spawn(async move {
            ensure_node_relays_connected().await;

            let Some(client) = crate::stores::nostr_client::get_client() else {
                error_msg.set(Some("Nostr client not available".to_string()));
                sending.set(false);
                return;
            };
            let reply_filter = Filter::new()
                .kind(Kind::PrivateDirectMessage)
                .author(node_pk)
                .pubkey(keys.public_key())
                .limit(0);
            let targets: Vec<_> = node
                .relays
                .iter()
                .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
                .map(|url| (url, vec![reply_filter.clone()]))
                .collect();
            let sub_target = if targets.is_empty() {
                SubTarget::Auto(reply_filter)
            } else {
                SubTarget::Targeted(targets)
            };
            let mut reply_watch = match ReqWatcher::open(
                client,
                sub_target,
                None,
                "mostro admin_add_solver",
            )
            .await
            {
                Ok(w) => w,
                Err(e) => {
                    error_msg.set(Some(format!("Failed to watch daemon reply: {e}")));
                    sending.set(false);
                    return;
                }
            };

            let message = admin_add_solver(npub, permission);
            let sent_req_id = message.get_inner_message_kind().request_id;
            let pow = resolve_effective_pow_for_action(&node, node_pk, &MostroAction::AdminAddSolver).await;

            if let Err(e) = send_mostro_message(
                &message, &keys, &keys, node_pk, &node.relays, pow,
            )
            .await
            {
                reply_watch.close().await;
                error_msg.set(Some(format!("Failed to add solver: {e}")));
                sending.set(false);
                return;
            }

            let watch_keys = keys.clone();
            let (reply, _) = reply_watch
                .wait(Duration::from_secs(15), move |event: nostr::event::Event| {
                    let watch_keys = watch_keys.clone();
                    async move {
                        let unwrapped = unwrap_mostro_response(&event, &watch_keys).await.ok()??;
                        let inner = unwrapped.message.get_inner_message_kind();
                        if sent_req_id.is_some()
                            && inner.request_id.is_some()
                            && inner.request_id != sent_req_id
                        {
                            return None;
                        }
                        if matches!(inner.action, MostroAction::AdminAddSolver | MostroAction::CantDo) {
                            Some(unwrapped)
                        } else {
                            None
                        }
                    }
                })
                .await;
            reply_watch.close().await;

            match reply {
                Some(u) => {
                    let inner = u.message.get_inner_message_kind();
                    match inner.action {
                        MostroAction::AdminAddSolver => {
                            success_msg.set(Some(
                                "Solver confirmed and registered by daemon.".to_string(),
                            ));
                            npub_input.set(String::new());
                        }
                        MostroAction::CantDo => {
                            let reason = match &inner.payload {
                                Some(MostroPayload::CantDo(Some(r))) => cant_do_message(r),
                                _ => "Daemon refused solver registration (requires daemon owner key).".to_string(),
                            };
                            error_msg.set(Some(reason));
                        }
                        _ => {}
                    }
                }
                None => {
                    error_msg.set(Some(
                        "No confirmation received within 15s. Ensure you loaded the daemon owner's admin nsec and relays are connected."
                            .to_string(),
                    ));
                }
            }
            sending.set(false);
        });
    };

    rsx! {
        div { class: "min-h-screen bg-background pb-24",
            MostroHeader {
                back_to: Some(Route::MostroAdminDisputes {}),
                title: Some("Add Dispute Solver".to_string()),
            }

            div { class: "max-w-3xl mx-auto px-3 sm:px-4 py-5 space-y-4",
            p { class: "text-sm text-muted-foreground",
                "Register a new dispute solver. The solver will be able to take and resolve \
                 disputes on this Mostro daemon."
            }

            // Success message
            if let Some(msg) = success_msg.read().as_ref() {
                div { class: "p-3.5 bg-emerald-500/10 border border-emerald-500/30 rounded-2xl text-sm text-emerald-600 dark:text-emerald-400",
                    "{msg}"
                }
            }

            // Error message
            if let Some(msg) = error_msg.read().as_ref() {
                div { class: "p-3.5 bg-red-500/10 border border-red-500/30 rounded-2xl text-sm text-red-500",
                    "{msg}"
                }
            }

            // Form
            div { class: "space-y-4 bg-card border border-border rounded-2xl p-5",
                div { class: "space-y-1",
                    label { class: "text-sm font-medium", "Solver npub" }
                    input {
                        class: "w-full px-3 py-2 bg-background border border-border rounded-lg \
                               text-sm focus:outline-none focus:ring-1 focus:ring-primary",
                        r#type: "text",
                        placeholder: "npub1...",
                        value: "{npub_input}",
                        oninput: move |e| npub_input.set(e.value()),
                        disabled: *sending.read(),
                    }
                }

                div { class: "space-y-1",
                    label { class: "text-sm font-medium", "Permission level" }
                    div { class: "flex gap-2",
                        button {
                            class: if !*read_only.read() {
                                "flex-1 px-3 py-2 bg-primary text-primary-foreground rounded-lg text-sm font-medium"
                            } else {
                                "flex-1 px-3 py-2 border border-border rounded-lg text-sm text-muted-foreground"
                            },
                            onclick: move |_| read_only.set(false),
                            disabled: *sending.read(),
                            "Read-Write"
                        }
                        button {
                            class: if *read_only.read() {
                                "flex-1 px-3 py-2 bg-primary text-primary-foreground rounded-lg text-sm font-medium"
                            } else {
                                "flex-1 px-3 py-2 border border-border rounded-lg text-sm text-muted-foreground"
                            },
                            onclick: move |_| read_only.set(true),
                            disabled: *sending.read(),
                            "Read-Only"
                        }
                    }
                    p { class: "text-xs text-muted-foreground",
                        if *read_only.read() {
                            "Read-only solvers can view disputes and chat with parties but cannot settle or cancel."
                        } else {
                            "Read-write solvers can take disputes, settle, and cancel trades."
                        }
                    }
                }

                button {
                    class: "w-full px-4 py-2.5 bg-primary text-primary-foreground rounded-xl text-sm \
                           font-semibold hover:bg-primary/90 transition disabled:opacity-50 cursor-pointer",
                    onclick: on_submit,
                    disabled: *sending.read() || npub_input.read().trim().is_empty(),
                    if *sending.read() { "Adding..." } else { "Add Solver" }
                }
            }
            }
        }
    }
}
