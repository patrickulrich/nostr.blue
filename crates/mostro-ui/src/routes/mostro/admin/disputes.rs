//! Admin/solver dispute list page.
//!
//! `/p2p/admin/disputes` — lists all disputes (kind 38386) from the
//! configured daemon. Requires admin keys to be loaded.
//!
//! Subscribes to kind 38386 events and renders dispute cards with status
//! badges. Clicking a dispute navigates to the detail page.

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{LockIcon, RefreshIcon, ShieldIcon, UsersIcon};
use crate::components::mostro::admin::SerberoHandoffBanner;
use crate::components::ClientInitializing;
use crate::routes::mostro::header::{MostroHeader, MostroHubTab};
use crate::stores::mostro::{
    admin_keys, dispute_store, ensure_node_relays_connected, solver_dms, try_get_node_config,
};
use dioxus::prelude::*;
use nostr::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

async fn fetch_daemon_disputes(pk: PublicKey, relays: &[String]) -> Result<usize, String> {
    ensure_node_relays_connected().await;
    let client = crate::stores::nostr_client::get_client()
        .ok_or_else(|| "Nostr client not initialized".to_string())?;
    let filter = Filter::new()
        .kind(Kind::Custom(38386))
        .author(pk)
        .limit(100);
    let targets: Vec<_> = relays
        .iter()
        .filter_map(|u| nostr::types::RelayUrl::parse(u).ok())
        .map(|url| (url, vec![filter.clone()]))
        .collect();
    if targets.is_empty() {
        log::warn!("Dispute backfill skipped: no valid daemon relays configured (fail-closed)");
        return Err("No valid daemon relays configured".to_string());
    }
    let target = crate::stores::nostr_client::FetchTarget::Targeted(targets);
    let events = crate::stores::nostr_client::fetch_with_client(
        &client,
        target,
        crate::stores::nostr_client::FetchProfile::Std,
    )
    .await
    .map_err(|e| format!("{e}"))?;
    let mut parsed_count = 0usize;
    for event in events.into_iter() {
        if let Some(d) = dispute_store::parse_dispute_event(&event) {
            dispute_store::upsert(d);
            parsed_count += 1;
        }
    }
    Ok(parsed_count)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DisputeFilter {
    NeedsAttention,
    Active,
    Resolved,
    All,
}

/// Admin dispute list. Shows all disputes from the configured daemon,
/// Serbero handoff alerts, and in-progress solver backfill/recovery.
#[component]
pub fn MostroAdminDisputes() -> Element {
    let nav = navigator();
    let toast = consume_toast();
    let client_initialized = *crate::stores::nostr_client::CLIENT_INITIALIZED.read();
    let mut recovering_inbox = use_signal(|| false);
    let mut active_filter = use_signal(|| DisputeFilter::NeedsAttention);
    let mut filter_user_selected = use_signal(|| false);

    // Load persisted solver key + encrypted solver DM/dispute caches unconditionally.
    use_effect(move || {
        admin_keys::init();
        solver_dms::init_from_cache();
    });

    let admin_keys_opt = admin_keys::try_get().map(|a| a.keys);
    let admin_keys_loaded = admin_keys_opt.is_some();
    let node_cfg = try_get_node_config();
    let daemon_pk_hex = node_cfg
        .as_ref()
        .map(|n| n.pubkey.clone())
        .unwrap_or_default();
    let daemon_relays: Vec<String> = node_cfg
        .as_ref()
        .map(|n| n.relays.clone())
        .unwrap_or_default();
    let daemon_pk = if client_initialized && admin_keys_loaded {
        crate::stores::mostro::parse_node_pubkey(&daemon_pk_hex).ok()
    } else {
        None
    };

    // Reactive cold-start backfill: tracks `CLIENT_INITIALIZED`, `MOSTRO_NODE_CONFIG`,
    // and `admin_keys` so direct navigation to `/mostro/admin/disputes` hydrates
    // kind-38386 disputes and Serbero handoffs as soon as config & keys load.
    let mut backfilled_for = use_signal(|| Option::<(String, String)>::None);
    use_effect(move || {
        if !*crate::stores::nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        let Some(akeys) = admin_keys::try_get().map(|a| a.keys) else {
            return;
        };
        let Some(cfg) = crate::stores::mostro::MOSTRO_NODE_CONFIG.read().clone() else {
            return;
        };
        let Ok(pk) = crate::stores::mostro::parse_node_pubkey(&cfg.pubkey) else {
            return;
        };
        let dedup_key = (pk.to_hex(), akeys.public_key().to_hex());
        if backfilled_for.peek().as_ref() == Some(&dedup_key) {
            return;
        }
        backfilled_for.set(Some(dedup_key));
        let relays = cfg.relays.clone();
        spawn(async move {
            if let Err(e) = fetch_daemon_disputes(pk, &relays).await {
                log::warn!("Failed to fetch disputes: {e}");
            }
            solver_dms::backfill_solver_inbox(&akeys, pk, &relays).await;
        });
    });

    // Live subscription for Serbero / trusted assistant handoff DMs addressed to solver key.
    {
        let trusted = solver_dms::trusted_assistant_pubkeys();
        let serbero_filter = if client_initialized && !trusted.is_empty() {
            admin_keys_opt
                .as_ref()
                .map(|k| {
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
            daemon_relays.clone(),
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

    // Targeted live subscription on the daemon's own relays for kind 38386
    // dispute events (avoids NIP-65 GOSSIP blackhole).
    {
        let live_f = daemon_pk.map(|pk| {
            Filter::new()
                .kind(Kind::Custom(38386))
                .author(pk)
                .since(crate::stores::mostro::client::live_since_timestamp())
        });
        crate::hooks::use_relay_subscription_to(
            live_f,
            None,
            daemon_relays.clone(),
            move |event: &nostr::event::Event| {
                if let Some(d) = dispute_store::parse_dispute_event(event) {
                    dispute_store::upsert(d);
                }
            },
        );
    }

    if !client_initialized {
        return rsx! {
            div { class: "bg-background",
                MostroHeader { active_tab: MostroHubTab::Solver }
                div { class: "max-w-4xl mx-auto px-4 py-6",
                    ClientInitializing {}
                }
            }
        };
    }

    if !admin_keys_loaded {
        return rsx! {
            div { class: "bg-background",
                MostroHeader { active_tab: MostroHubTab::Solver }
                div { class: "max-w-3xl mx-auto px-4 py-12",
                    div { class: "p-8 rounded-2xl border border-border bg-card text-center space-y-4",
                        div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-primary",
                            LockIcon { class: "w-6 h-6".to_string() }
                        }
                        div { class: "space-y-1",
                            h3 { class: "text-lg font-semibold", "Solver Keys Required" }
                            p { class: "text-sm text-muted-foreground max-w-md mx-auto",
                                "Configure your solver nsec in Settings → Mostro to access the dispute resolution workbench."
                            }
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl text-sm font-medium hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| { let _ = nav.push(crate::route_paths::settings_mostro()); },
                            "Go to Mostro Settings"
                        }
                    }
                }
            }
        };
    }

    let disputes = dispute_store::filter_for_daemon(&daemon_pk_hex);
    let mut sorted: Vec<_> = disputes;
    sorted.sort_compact_by_key(|d| std::cmp::Reverse(d.created_at));

    let is_resolved_status = |s: dispute_store::DisputeStatus| {
        matches!(
            s,
            dispute_store::DisputeStatus::Settled
                | dispute_store::DisputeStatus::SellerRefunded
                | dispute_store::DisputeStatus::Released
                | dispute_store::DisputeStatus::CooperativelyCanceled
        )
    };
    let is_needs_attention = |d: &dispute_store::Dispute| {
        d.status == dispute_store::DisputeStatus::Initiated
            || (d.status == dispute_store::DisputeStatus::InProgress
                && solver_dms::dms_for_dispute(&d.dispute_id)
                    .iter()
                    .any(|dm| dm.needs_action()))
    };

    let needs_attention_count = sorted.iter().filter(|d| is_needs_attention(d)).count();
    let active_count = sorted.iter().filter(|d| !is_resolved_status(d.status)).count();
    let resolved_count = sorted.iter().filter(|d| is_resolved_status(d.status)).count();
    let total_count = sorted.len();

    let cur_filter = if *filter_user_selected.read() {
        *active_filter.read()
    } else if needs_attention_count > 0 {
        DisputeFilter::NeedsAttention
    } else if active_count > 0 {
        DisputeFilter::Active
    } else {
        DisputeFilter::All
    };
    let visible: Vec<_> = sorted
        .into_iter()
        .filter(|d| match cur_filter {
            DisputeFilter::NeedsAttention => is_needs_attention(d),
            DisputeFilter::Active => !is_resolved_status(d.status),
            DisputeFilter::Resolved => is_resolved_status(d.status),
            DisputeFilter::All => true,
        })
        .collect();

    rsx! {
        div { class: "bg-background",
            MostroHeader { active_tab: MostroHubTab::Solver }

            div { class: "max-w-4xl mx-auto px-3 sm:px-4 py-4 space-y-4",
                // Action toolbar & filter tabs
                div { class: "flex items-center justify-between gap-2 flex-wrap",
                    div { class: "flex items-center gap-1.5 flex-wrap",
                        for (tab, label, count) in [
                            (DisputeFilter::NeedsAttention, "Needs Attention", needs_attention_count),
                            (DisputeFilter::Active, "Active", active_count),
                            (DisputeFilter::Resolved, "Resolved", resolved_count),
                            (DisputeFilter::All, "All", total_count),
                        ] {
                            button {
                                key: "{label}",
                                r#type: "button",
                                class: if cur_filter == tab {
                                    "px-3 py-1.5 rounded-full text-xs font-semibold bg-primary text-primary-foreground cursor-pointer tabular-nums"
                                } else {
                                    "px-3 py-1.5 rounded-full text-xs font-medium bg-card border border-border text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer tabular-nums"
                                },
                                onclick: move |_| {
                                    filter_user_selected.set(true);
                                    active_filter.set(tab);
                                },
                                "{label} ({count})"
                            }
                        }
                    }
                    div { class: "flex items-center gap-2",
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 border border-border bg-card rounded-xl text-xs font-medium hover:bg-accent transition disabled:opacity-50 cursor-pointer",
                            title: "Backfill solver DMs and recover in-progress dispute details",
                            disabled: *recovering_inbox.read(),
                            onclick: {
                                let akeys = admin_keys_opt.clone();
                                let dpk = daemon_pk;
                                let relays = daemon_relays.clone();
                                move |_| {
                                    let (Some(keys), Some(pk)) = (akeys.clone(), dpk) else { return };
                                    let relays = relays.clone();
                                    recovering_inbox.set(true);
                                    spawn(async move {
                                        let disputes_res = fetch_daemon_disputes(pk, &relays).await;
                                        solver_dms::backfill_solver_inbox(&keys, pk, &relays).await;
                                        let handoff_count = solver_dms::unacknowledged_handoffs().len();
                                        match disputes_res {
                                            Ok(n) => {
                                                toast.info(
                                                    "Disputes & inbox synced".to_string(),
                                                    ToastOptions::new()
                                                        .description(format!(
                                                            "Synced {n} dispute event(s) and {handoff_count} open handoff(s)."
                                                        ))
                                                        .duration(Duration::from_secs(3)),
                                                );
                                            }
                                            Err(e) => {
                                                toast.warning(
                                                    "Partial sync".to_string(),
                                                    ToastOptions::new()
                                                        .description(format!(
                                                            "Solver inbox synced, but dispute list fetch failed: {e}"
                                                        ))
                                                        .duration(Duration::from_secs(4)),
                                                );
                                            }
                                        }
                                        recovering_inbox.set(false);
                                    });
                                }
                            },
                            RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                            if *recovering_inbox.read() { "Syncing…" } else { "Recover In-Progress" }
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 bg-primary text-primary-foreground rounded-xl text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                            title: "Add Solver",
                            onclick: move |_| { let _ = nav.push(crate::route_paths::mostro_admin_solvers()); },
                            UsersIcon { class: "w-3.5 h-3.5".to_string() }
                            "Add Solver"
                        }
                    }
                }

                SerberoHandoffBanner {}

                if visible.is_empty() {
                    div { class: "p-10 rounded-2xl border border-border bg-card text-center space-y-3",
                        div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-primary",
                            ShieldIcon { class: "w-6 h-6".to_string() }
                        }
                        h3 { class: "text-base font-semibold",
                            if total_count == 0 {
                                "No disputes on this daemon"
                            } else {
                                "No disputes match this filter"
                            }
                        }
                        p { class: "text-sm text-muted-foreground max-w-md mx-auto",
                            "Disputes from the configured Mostro daemon appear here in real time."
                        }
                    }
                } else {
                    div { class: "space-y-2.5",
                        for dispute in visible {
                            {
                                let d = dispute.clone();
                                let did = d.dispute_id.clone();
                                let status_cls = match d.status {
                                    dispute_store::DisputeStatus::Initiated =>
                                        "bg-destructive/10 text-destructive border-destructive/25",
                                    dispute_store::DisputeStatus::InProgress =>
                                        "bg-amber-500/10 text-amber-600 dark:text-amber-400 border-amber-500/25",
                                    dispute_store::DisputeStatus::SellerRefunded =>
                                        "bg-blue-500/10 text-blue-600 dark:text-blue-400 border-blue-500/25",
                                    dispute_store::DisputeStatus::Settled =>
                                        "bg-emerald-500/10 text-emerald-600 dark:text-emerald-400 border-emerald-500/25",
                                    dispute_store::DisputeStatus::Released =>
                                        "bg-emerald-500/10 text-emerald-600 dark:text-emerald-400 border-emerald-500/25",
                                    dispute_store::DisputeStatus::CooperativelyCanceled =>
                                        "bg-muted text-muted-foreground border-border",
                                };
                                let short_id =
                                    nostrblue_protocol::format::truncate_mid(&d.dispute_id, 8, 4, "…");
                                let has_serbero_handoff = d.status == dispute_store::DisputeStatus::InProgress
                                    && solver_dms::dms_for_dispute(&d.dispute_id)
                                        .iter()
                                        .any(|dm| dm.needs_action());
                                let cached_info = solver_dms::get_solver_dispute_info(&d.dispute_id);
                                let age_str = crate::utils::format::format_relative_time_or(
                                    d.created_at.max(0) as u64,
                                    "just now",
                                );
                                rsx! {
                                    button {
                                        key: "{d.dispute_id}",
                                        r#type: "button",
                                        class: if has_serbero_handoff {
                                            "w-full p-4 bg-card border-2 border-amber-500/50 rounded-2xl hover:bg-accent/60 transition text-left cursor-pointer"
                                        } else {
                                            "w-full p-4 bg-card border border-border rounded-2xl hover:bg-accent/60 transition text-left cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            let _ = nav.push(crate::route_paths::mostro_admin_dispute_detail(&(did.clone())));
                                        },
                                        div { class: "flex items-center justify-between gap-2 flex-wrap",
                                            span { class: "text-sm font-semibold font-mono", "{short_id}" }
                                            div { class: "flex items-center gap-1.5",
                                                if has_serbero_handoff {
                                                    span { class: "text-[11px] font-semibold px-2 py-0.5 rounded-full bg-amber-500/20 text-amber-700 dark:text-amber-300 border border-amber-500/40",
                                                        "Serbero Handoff · Take Over"
                                                    }
                                                }
                                                span { class: "text-xs px-2.5 py-0.5 rounded-full border {status_cls}",
                                                    {d.status.label()}
                                                }
                                            }
                                        }
                                        div { class: "mt-1.5 flex items-center justify-between gap-2 flex-wrap text-xs text-muted-foreground tabular-nums",
                                            span {
                                                "Initiator: {d.initiator_label()}"
                                                if let Some(ref ci) = cached_info {
                                                    " · {crate::utils::format::format_sats_with_separator(ci.amount.max(0) as u64)} sats · {ci.payment_method}"
                                                }
                                            }
                                            span { class: "text-[11px]", "{age_str}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Convenience trait for rendering dispute initiator label.
trait DisputeInitiatorExt {
    fn initiator_label(&self) -> &'static str;
}

impl DisputeInitiatorExt for dispute_store::Dispute {
    fn initiator_label(&self) -> &'static str {
        match self.initiator {
            dispute_store::DisputeInitiator::Buyer => "Buyer",
            dispute_store::DisputeInitiator::Seller => "Seller",
            dispute_store::DisputeInitiator::Unknown => "Unknown",
        }
    }
}
