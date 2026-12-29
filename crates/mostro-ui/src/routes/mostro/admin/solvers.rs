//! Admin/solver management page.
//!
//! `/mostro/admin/solvers` — register new dispute solvers with the Mostro
//! daemon. Requires the daemon's admin key to be loaded.
//!
//! Sends `Action::AdminAddSolver` with `Payload::TextMessage("npub[:permission]")`
//! per `mostro/src/app/admin_add_solver.rs:12-44`.

use crate::components::icons::{LockIcon, ShieldIcon};
use crate::components::{ClientInitializing, CopyButton};
use crate::routes::mostro::header::MostroHeader;
use crate::stores::mostro::{
    admin_add_solver, admin_keys, cant_do_message, ensure_node_relays_connected,
    resolve_effective_pow_for_action, send_mostro_message, try_get_node_config,
    unwrap_mostro_response, SolverPermission,
};
use crate::stores::subscription_manager::{ReqWatcher, SubTarget};
use crate::utils::format::format_npub_short;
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
    let mut added_solvers = use_signal(Vec::<(String, &'static str)>::new);

    use_effect(move || {
        admin_keys::init();
    });

    let admin_keys_opt = admin_keys::try_get();
    let admin_keys_loaded = admin_keys_opt.is_some();
    let active_node = try_get_node_config();

    if !*crate::stores::nostr_client::CLIENT_INITIALIZED.read() {
        return rsx! {
            div { class: "bg-background",
                MostroHeader {
                    back_to: Some(crate::route_paths::mostro_admin_disputes().into()),
                    title: Some("Add Dispute Solver".to_string()),
                }
                div { class: "max-w-3xl mx-auto px-4 py-6 pt-[var(--shell-warning-dock-height,0px)] lg:pt-6",
                    ClientInitializing {}
                }
            }
        };
    }

    if !admin_keys_loaded {
        return rsx! {
            div { class: "bg-background",
                MostroHeader {
                    back_to: Some(crate::route_paths::mostro_admin_disputes().into()),
                    title: Some("Add Dispute Solver".to_string()),
                }
                div { class: "max-w-3xl mx-auto px-4 py-12 pt-[var(--shell-warning-dock-height,0px)] lg:pt-12",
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
                            onclick: move |_| { let _ = nav.push(crate::route_paths::settings_mostro()); },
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
            let message = admin_add_solver(npub.clone(), permission);
            let perm_label = match permission {
                SolverPermission::ReadOnly => "Read-Only",
                SolverPermission::ReadWrite => "Read-Write",
            };
            let sent_req_id = message.get_inner_message_kind().request_id;
            let pow = resolve_effective_pow_for_action(
                &node,
                node_pk,
                &MostroAction::AdminAddSolver,
            )
            .await;

            let reply_filter = Filter::new()
                .kind(Kind::PrivateDirectMessage)
                .author(node_pk)
                .pubkey(keys.public_key())
                .since(crate::stores::mostro::client::live_since_timestamp());
            let targets: Vec<_> = node
                .relays
                .iter()
                .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
                .map(|url| (url, vec![reply_filter.clone()]))
                .collect();
            if targets.is_empty() {
                error_msg.set(Some("No valid daemon relays configured.".to_string()));
                sending.set(false);
                return;
            }
            let mut reply_watch = match ReqWatcher::open(
                client,
                SubTarget::Targeted(targets),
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
                        // When admin key == daemon key (daemon owner), our own
                        // outbound request is signed (`signature.is_some()`), while
                        // the daemon's real reply is unsigned (`signature.is_none()`).
                        if node_pk == watch_keys.public_key() && unwrapped.signature.is_some() {
                            return None;
                        }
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
                            added_solvers.write().push((npub.clone(), perm_label));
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
        div { class: "bg-background",
            MostroHeader {
                back_to: Some(crate::route_paths::mostro_admin_disputes().into()),
                title: Some("Add Dispute Solver".to_string()),
            }

            div { class: "max-w-3xl mx-auto px-3 sm:px-4 py-5 pt-[var(--shell-warning-dock-height,0px)] lg:pt-5 space-y-4",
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
                div { class: "p-3.5 bg-destructive/10 border border-destructive/30 rounded-2xl text-sm text-destructive",
                    "{msg}"
                }
            }

            // Form
            div { class: "space-y-4 bg-card border border-border rounded-2xl p-5",
                div { class: "space-y-1",
                    label { class: "text-sm font-medium", "Solver npub" }
                    input {
                        class: "w-full px-3 py-2 bg-background border border-border rounded-xl \
                               text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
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
                            r#type: "button",
                            class: if !*read_only.read() {
                                "flex-1 px-3 py-2 bg-primary text-primary-foreground rounded-xl text-sm font-medium cursor-pointer"
                            } else {
                                "flex-1 px-3 py-2 border border-border rounded-xl text-sm text-muted-foreground hover:text-foreground cursor-pointer"
                            },
                            onclick: move |_| read_only.set(false),
                            disabled: *sending.read(),
                            "Read-Write"
                        }
                        button {
                            r#type: "button",
                            class: if *read_only.read() {
                                "flex-1 px-3 py-2 bg-primary text-primary-foreground rounded-xl text-sm font-medium cursor-pointer"
                            } else {
                                "flex-1 px-3 py-2 border border-border rounded-xl text-sm text-muted-foreground hover:text-foreground cursor-pointer"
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
                    r#type: "button",
                    class: "w-full px-4 py-2.5 bg-primary text-primary-foreground rounded-xl text-sm \
                           font-semibold hover:bg-primary/90 transition disabled:opacity-50 cursor-pointer",
                    onclick: on_submit,
                    disabled: *sending.read() || npub_input.read().trim().is_empty(),
                    if *sending.read() { "Adding..." } else { "Add Solver" }
                }
            }

            // Known Solvers & Assistants Roster on Active Daemon
            div { class: "bg-card border border-border rounded-2xl p-5 space-y-3",
                div { class: "flex items-center gap-2",
                    ShieldIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                    h2 { class: "text-sm font-semibold text-foreground", "Known Solvers & Assistants" }
                }
                div { class: "space-y-2 text-xs",
                    if let Some(ref ak) = admin_keys_opt {
                        {
                            let pk_hex = ak.keys.public_key().to_hex();
                            let pk_npub = ak.keys.public_key().to_bech32().unwrap_or_else(|_| pk_hex.clone());
                            let is_owner = active_node
                                .as_ref()
                                .is_some_and(|n| n.pubkey.eq_ignore_ascii_case(&pk_hex));
                            rsx! {
                                div { class: "p-2.5 rounded-xl bg-muted/40 border border-border/70 flex items-center justify-between gap-2 flex-wrap",
                                    div { class: "flex items-center gap-2 min-w-0",
                                        span { class: "px-2 py-0.5 rounded-full bg-primary/12 text-primary font-semibold text-[10px]",
                                            if is_owner { "Loaded Admin (Daemon Owner)" } else { "Loaded Solver" }
                                        }
                                        code { class: "font-mono text-foreground", "{format_npub_short(&pk_npub)}" }
                                    }
                                    CopyButton {
                                        value: pk_npub,
                                        class: "px-2 py-0.5 border border-border rounded text-[11px]".to_string(),
                                    }
                                }
                            }
                        }
                    }
                    if let Some(serb) = active_node.as_ref().and_then(|n| n.serbero.as_ref()) {
                        div { class: "p-2.5 rounded-xl bg-muted/40 border border-border/70 flex items-center justify-between gap-2 flex-wrap",
                            div { class: "flex items-center gap-2 min-w-0",
                                span { class: "px-2 py-0.5 rounded-full bg-sky-500/15 text-sky-700 dark:text-sky-300 font-semibold text-[10px]",
                                    "Serbero Assistant"
                                }
                                code { class: "font-mono text-foreground", "{format_npub_short(serb)}" }
                            }
                            CopyButton {
                                value: serb.clone(),
                                class: "px-2 py-0.5 border border-border rounded text-[11px]".to_string(),
                            }
                        }
                    }
                    for (added_npub, perm) in added_solvers.read().iter() {
                        div {
                            key: "{added_npub}",
                            class: "p-2.5 rounded-xl bg-emerald-500/8 border border-emerald-500/25 flex items-center justify-between gap-2 flex-wrap",
                            div { class: "flex items-center gap-2 min-w-0",
                                span { class: "px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 font-semibold text-[10px]",
                                    "Added · {perm}"
                                }
                                code { class: "font-mono text-foreground", "{format_npub_short(added_npub)}" }
                            }
                            CopyButton {
                                value: added_npub.clone(),
                                class: "px-2 py-0.5 border border-border rounded text-[11px]".to_string(),
                            }
                        }
                    }
                }
            }
            }
        }
    }
}
