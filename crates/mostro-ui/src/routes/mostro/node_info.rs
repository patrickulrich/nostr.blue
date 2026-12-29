//! Dedicated Mostro Node Info & Capabilities page (`/mostro/node`).
//!
//! Surfaces the full kind-38385 daemon capability manifest, live kind-38389
//! subsystem health telemetry, live per-relay connectivity via `nostr-sdk`
//! `Monitor`, `mostro-rates` spot quote freshness, daemon Kind-0 profile
//! with Web-of-Trust transparency (`ProfileTrustBadge` / `ProfileTrustSheet`),
//! payer anti-triangulation thresholds, trust issuers, user's own reputation
//! snapshot, and portable reputation controls.

use crate::components::icons::{
    AlertTriangleIcon, ArrowsExchangeIcon, AwardIcon, BoltIcon, CheckCircleIcon,
    ChevronRightAltIcon, ExternalLinkIcon, GlobeIcon, LockIcon, RefreshIcon, ShieldIcon,
    StarFilledIcon, WalletIcon,
};
use crate::components::mostro::daemon_health_badge::{DaemonHealthBadge, DaemonHealthDetails};
use crate::components::mostro::reputation_portability_card::ReputationPortabilityCard;
use crate::components::mostro::use_mostro_back_dismiss;
use crate::components::{
    ClientInitializing, CopyButton, DaemonDiscoveryModal, ProfileTrustBadge, ProfileTrustSheet,
    UserAvatar,
};
use crate::routes::mostro::header::{MostroHeader, MostroHubTab};
use crate::services::payments::btc_price::{
    mostro_rates_are_fresh, RateTableStoreExt, MOSTRO_RATES, MOSTRO_RATES_EVENT_CREATED_AT,
    MOSTRO_RATES_FETCHED_AT,
};
use crate::stores::mostro::{
    self, health_store, MOSTRO_NODE_CONFIG, MOSTRO_NODE_INFO, MOSTRO_PRIVACY_MODE, OWN_REPUTATION,
};
use crate::stores::nostr_client;
use crate::stores::profiles;
use crate::utils::format::{
    format_npub_short, format_relative_time_or, format_sats_with_separator,
};
use dioxus::prelude::*;
use nostr::types::url::RelayUrl;
use nostr_sdk::monitor::MonitorNotification;
use nostr_sdk::relay::{Relay, RelayStatus};
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

fn canonical_relay_url(raw: &str) -> String {
    RelayUrl::parse(raw.trim())
        .map(|u| u.to_string())
        .unwrap_or_else(|_| raw.trim().to_string())
}

fn relay_status_visual(status: Option<RelayStatus>) -> (&'static str, &'static str, &'static str) {
    match status {
        Some(RelayStatus::Connected) => (
            "bg-emerald-500",
            "Connected",
            "text-emerald-700 dark:text-emerald-300",
        ),
        Some(RelayStatus::Connecting | RelayStatus::Pending) => (
            "bg-amber-500 animate-pulse",
            "Connecting",
            "text-amber-700 dark:text-amber-300",
        ),
        Some(RelayStatus::Sleeping | RelayStatus::Initialized) => (
            "bg-muted-foreground/60",
            "Idle",
            "text-muted-foreground",
        ),
        Some(
            RelayStatus::Disconnected
            | RelayStatus::Terminated
            | RelayStatus::Banned
            | RelayStatus::Shutdown,
        )
        | None => ("bg-destructive", "Offline", "text-destructive"),
    }
}

#[component]
pub fn MostroNodeInfo() -> Element {
    let toast = consume_toast();
    let mut show_discovery = use_signal(|| false);
    let mut trust_sheet_open = use_signal(|| false);
    let ore_stats = use_signal(|| Option::<crate::services::brainstorm::PubkeyStatsResponse>::None);
    let mut refreshing = use_signal(|| false);
    let mut reconnecting_relay = use_signal(|| Option::<String>::None);
    let mut relay_statuses = use_signal(HashMap::<String, RelayStatus>::new);
    let stale = crate::hooks::use_stale_guard();
    let relay_stale = crate::hooks::use_stale_guard();

    use_mostro_back_dismiss(
        *show_discovery.read(),
        EventHandler::new(move |_| show_discovery.set(false)),
    );
    use_mostro_back_dismiss(
        *trust_sheet_open.read(),
        EventHandler::new(move |_| trust_sheet_open.set(false)),
    );

    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
    let client_gen = nostr_client::client_generation();
    let node_cfg = MOSTRO_NODE_CONFIG.read().clone();
    let live_info = MOSTRO_NODE_INFO.read().clone();
    let own_rep = OWN_REPUTATION.read().clone();
    let privacy_mode = *MOSTRO_PRIVACY_MODE.read();

    let daemon_pk_str = node_cfg
        .as_ref()
        .map(|c| c.pubkey.clone())
        .unwrap_or_default();
    let relays_key = node_cfg
        .as_ref()
        .map(|c| c.relays.join("|"))
        .unwrap_or_default();

    // Queue daemon Kind-0 profile + refresh kind-38385 / kind-38389 when mounted or daemon changes.
    use_effect(use_reactive!(|(client_initialized, daemon_pk_str)| {
        if !client_initialized || daemon_pk_str.is_empty() {
            return;
        }
        profiles::queue_profile_request(daemon_pk_str.clone());
        let stamp = stale.bump();
        spawn(async move {
            let cfg_opt = MOSTRO_NODE_CONFIG.read().clone();
            if let Some(cfg) = cfg_opt
                && let Ok(pk) = mostro::parse_node_pubkey(&cfg.pubkey)
            {
                mostro::ensure_node_relays_connected().await;
                let _ = mostro::client::fetch_and_apply_daemon_info(pk, &cfg.relays).await;
                if stale.is_stale(stamp) {
                    return;
                }
                health_store::fetch_health_for_daemons(&[pk], &cfg.relays).await;
            }
        });
    }));

    // Live per-relay connectivity driven by nostr-sdk Monitor + all-relays pool snapshot.
    use_effect(use_reactive!(|(client_initialized, client_gen, relays_key)| {
        if !client_initialized || relays_key.is_empty() {
            relay_statuses.set(HashMap::new());
            return;
        }
        let target_relays: HashSet<String> = relays_key
            .split('|')
            .filter(|s| !s.trim().is_empty())
            .map(canonical_relay_url)
            .collect();
        let stamp = relay_stale.bump();
        let _ = client_gen;
        spawn(async move {
            let Some(client) = nostr_client::get_client() else {
                return;
            };
            // Subscribe BEFORE taking the initial snapshot so no transition is missed.
            let mut monitor_rx = nostr_client::subscribe_monitor();

            let snapshot_statuses = |all: HashMap<RelayUrl, Relay>| {
                let mut map = HashMap::new();
                for (url, relay) in all {
                    let key = url.to_string();
                    if target_relays.contains(&key) {
                        map.insert(key, relay.status());
                    }
                }
                map
            };

            let initial = snapshot_statuses(client.relays().all().await);
            if relay_stale.is_stale(stamp) {
                return;
            }
            relay_statuses.set(initial);

            let Some(ref mut rx) = monitor_rx else {
                return;
            };
            loop {
                match rx.recv().await {
                    Ok(MonitorNotification::StatusChanged { relay_url, status }) => {
                        if relay_stale.is_stale(stamp) {
                            break;
                        }
                        let key = relay_url.to_string();
                        if target_relays.contains(&key) {
                            relay_statuses.write().insert(key, status);
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if relay_stale.is_stale(stamp) {
                            break;
                        }
                        if let Some(c) = nostr_client::get_client() {
                            let refreshed = snapshot_statuses(c.relays().all().await);
                            if !relay_stale.is_stale(stamp) {
                                relay_statuses.set(refreshed);
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }));

    let on_refresh = move |_| {
        let cfg_opt = MOSTRO_NODE_CONFIG.read().clone();
        let Some(cfg) = cfg_opt else {
            return;
        };
        let Ok(pk) = mostro::parse_node_pubkey(&cfg.pubkey) else {
            return;
        };
        let stamp = stale.bump();
        refreshing.set(true);
        spawn(async move {
            mostro::ensure_node_relays_connected().await;
            let info_res = mostro::client::fetch_and_apply_daemon_info(pk, &cfg.relays).await;
            let _ = mostro::sync_relays_from_nip65().await;
            health_store::fetch_health_for_daemons(&[pk], &cfg.relays).await;
            if !stale.is_stale(stamp) {
                refreshing.set(false);
                match info_res {
                    Some(_) => toast.info(
                        "Node info refreshed".to_string(),
                        ToastOptions::new().duration(Duration::from_secs(2)),
                    ),
                    None => toast.warning(
                        "No info event found".to_string(),
                        ToastOptions::new()
                            .description(
                                "Could not fetch kind 38385 capabilities from daemon relays."
                                    .to_string(),
                            )
                            .duration(Duration::from_secs(4)),
                    ),
                }
            }
        });
    };

    // Live `mostro-rates` snapshot for the exchange rate freshness card.
    let rates_fetched_at = *MOSTRO_RATES_FETCHED_AT.read();
    let rates_event_created_at = *MOSTRO_RATES_EVENT_CREATED_AT.read();
    let rates_fresh = mostro_rates_are_fresh();
    let (rates_count, btc_usd, btc_eur) = {
        let rates_store = MOSTRO_RATES.resolve().data();
        let map = rates_store.read();
        (map.len(), map.get("USD").copied(), map.get("EUR").copied())
    };
    let rates_ts = if rates_event_created_at > 0 {
        rates_event_created_at
    } else {
        rates_fetched_at
    };

    rsx! {
        div { class: "w-full pb-8",
            MostroHeader {
                active_tab: MostroHubTab::NodeInfo,
                on_open_discovery: move |_| show_discovery.set(true),
            }

            if !client_initialized {
                div { class: "max-w-4xl mx-auto px-4 py-8",
                    ClientInitializing {}
                }
            } else if let Some(ref cfg) = node_cfg {
                {
                    let profile = profiles::get_profile_tracked(&cfg.pubkey);
                    let community = mostro::find_by_pubkey(&cfg.pubkey);
                    let display_name = profile
                        .as_ref()
                        .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| community.map(|c| c.region.to_string()))
                        .or_else(|| cfg.label.clone().filter(|s| !s.trim().is_empty()))
                        .or_else(|| live_info.as_ref().and_then(|i| i.instance_name.clone()))
                        .unwrap_or_else(|| format_npub_short(&cfg.pubkey));
                    let avatar_pic = profile.as_ref().and_then(|p| p.picture.clone());
                    let about = profile
                        .as_ref()
                        .and_then(|p| p.about.clone())
                        .filter(|s| !s.trim().is_empty());
                    let health = health_store::get_health(&cfg.pubkey);
                    let maintenance =
                        live_info.as_ref().is_some_and(|i| i.maintenance_mode) || cfg.maintenance_mode;
                    let version_str = live_info
                        .as_ref()
                        .and_then(|i| i.mostro_version.clone())
                        .or_else(|| health.as_ref().and_then(|h| h.mostro_version.clone()));
                    let fee_pct = cfg
                        .fee
                        .map(|f| format!("{:.2}%", f * 100.0))
                        .unwrap_or_else(|| "Unknown".to_string());
                    let min_sats = cfg
                        .min_order_amount
                        .map(format_sats_with_separator)
                        .unwrap_or_else(|| "—".to_string());
                    let max_sats = cfg
                        .max_order_amount
                        .map(format_sats_with_separator)
                        .unwrap_or_else(|| "—".to_string());
                    let escrow_mode = cfg
                        .escrow_mode
                        .as_deref()
                        .or_else(|| live_info.as_ref().and_then(|i| i.escrow_mode.as_deref()))
                        .unwrap_or("lightning");
                    let cashu_mints = cfg.all_cashu_mint_urls();
                    let lnd_networks: Vec<String> = if !cfg.lnd_networks.is_empty() {
                        cfg.lnd_networks.clone()
                    } else {
                        live_info
                            .as_ref()
                            .map(|i| i.lnd_networks.clone())
                            .unwrap_or_default()
                    };
                    let lnd_version = live_info.as_ref().and_then(|i| i.lnd_version.clone());
                    let lnd_alias = live_info.as_ref().and_then(|i| i.lnd_node_alias.clone());
                    let lnd_uris = live_info.as_ref().and_then(|i| i.lnd_uris.clone());
                    let profile_route = crate::route_paths::profile(&(crate::utils::nips::nip19_urls::profile_route_id(&cfg.pubkey)));
                    let statuses_snap = relay_statuses.read().clone();
                    let connected_relay_count = cfg
                        .relays
                        .iter()
                        .filter(|r| {
                            statuses_snap.get(&canonical_relay_url(r))
                                == Some(&RelayStatus::Connected)
                        })
                        .count();
                    let all_relays_vec = cfg.relays.clone();

                    rsx! {
                        div { class: "max-w-4xl mx-auto px-4 py-5 space-y-5",
                            if maintenance {
                                div { class: "rounded-2xl border border-amber-500/40 bg-amber-500/10 p-4 flex items-start gap-3 text-sm text-amber-800 dark:text-amber-300",
                                    AlertTriangleIcon { class: "w-5 h-5 shrink-0 mt-0.5".to_string() }
                                    div {
                                        p { class: "font-semibold", "Daemon in Maintenance Mode" }
                                        p { class: "text-xs mt-0.5 opacity-90",
                                            "This daemon is currently draining active escrow. New order creation and taking are temporarily paused; existing trades can still settle."
                                        }
                                    }
                                }
                            }

                            // 1. Daemon Identity Hero Card
                            section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                                div { class: "flex items-start justify-between gap-4 flex-wrap",
                                    div { class: "flex items-start gap-3.5 min-w-0 flex-1",
                                        UserAvatar {
                                            picture: avatar_pic,
                                            name: display_name.clone(),
                                            class: "w-12 h-12 rounded-2xl shrink-0".to_string(),
                                            author_pubkey: Some(cfg.pubkey.clone()),
                                        }
                                        div { class: "min-w-0 space-y-1",
                                            div { class: "flex items-center gap-2 flex-wrap",
                                                h2 { class: "text-lg font-bold text-foreground truncate", "{display_name}" }
                                                if community.is_some() {
                                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-semibold bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border border-emerald-500/25",
                                                        CheckCircleIcon { class: "w-3 h-3".to_string() }
                                                        "Community Directory"
                                                    }
                                                }
                                                DaemonHealthBadge {
                                                    daemon_pubkey: cfg.pubkey.clone(),
                                                    expandable: false,
                                                }
                                                if let Some(ref ver) = version_str {
                                                    span { class: "px-2 py-0.5 rounded-full text-[11px] font-mono bg-muted text-muted-foreground",
                                                        "v{ver}"
                                                    }
                                                }
                                                span {
                                                    class: if cfg.protocol_version == 2 {
                                                        "px-2 py-0.5 rounded-full text-[11px] font-medium bg-primary/10 text-primary"
                                                    } else {
                                                        "px-2 py-0.5 rounded-full text-[11px] font-medium bg-destructive/15 text-destructive"
                                                    },
                                                    match cfg.protocol_version {
                                                        2 => "Protocol v2 · NIP-44".to_string(),
                                                        1 => "Protocol v1 (Unsupported)".to_string(),
                                                        0 => "Protocol Unknown".to_string(),
                                                        v => format!("Protocol v{v} (Upgrade Required)"),
                                                    }
                                                }
                                            }
                                            div { class: "flex items-center gap-2 flex-wrap",
                                                code {
                                                    class: "text-xs font-mono text-muted-foreground",
                                                    title: "{cfg.pubkey}",
                                                    "{format_npub_short(&cfg.pubkey)}"
                                                }
                                                CopyButton {
                                                    value: cfg.pubkey.clone(),
                                                    class: "px-2 py-0.5 border border-border rounded-md text-[11px]".to_string(),
                                                }
                                                ProfileTrustBadge {
                                                    pubkey_hex: cfg.pubkey.clone(),
                                                    is_own_profile: false,
                                                    on_open_sheet: move |_| trust_sheet_open.set(true),
                                                }
                                            }
                                            if let Some(ref bio) = about {
                                                p { class: "text-xs text-muted-foreground leading-relaxed line-clamp-2 pt-0.5",
                                                    "{bio}"
                                                }
                                            }
                                        }
                                    }
                                    div { class: "flex items-center gap-2 shrink-0 flex-wrap",
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border text-xs font-medium hover:bg-accent transition cursor-pointer disabled:opacity-50",
                                            disabled: *refreshing.read(),
                                            onclick: on_refresh,
                                            RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                            if *refreshing.read() { "Refreshing…" } else { "Refresh" }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                                            onclick: move |_| show_discovery.set(true),
                                            ArrowsExchangeIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Switch Daemon"
                                        }
                                        Link {
                                            to: profile_route,
                                            class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-xl border border-border text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition",
                                            ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Profile"
                                        }
                                    }
                                }

                                // Live Health Telemetry embedded
                                if let Some(h) = health {
                                    div { class: "pt-4 border-t border-border/60 space-y-2",
                                        h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                            "Live Subsystem Telemetry (kind 38389)"
                                        }
                                        DaemonHealthDetails { health: h }
                                    }
                                }
                            }

                            // 2. Trading Limits, Fees & Timing Grid
                            div { class: "grid grid-cols-1 md:grid-cols-2 gap-4",
                                section { class: "rounded-2xl border border-border bg-card p-5 space-y-3",
                                    div { class: "flex items-center gap-2",
                                        BoltIcon { class: "w-4 h-4 text-primary".to_string() }
                                        h3 { class: "text-sm font-semibold text-foreground", "Trading Limits & Fees" }
                                    }
                                    div { class: "space-y-2 text-xs",
                                        InfoRow { label: "Daemon Fee (split 50/50)", value: fee_pct }
                                        InfoRow { label: "Order Size Range", value: format!("{min_sats} – {max_sats} sats") }
                                        InfoRow {
                                            label: "Order Expiry",
                                            value: cfg.expiration_hours.map(|h| format!("{h} hours")).unwrap_or_else(|| "Daemon default".to_string()),
                                        }
                                        InfoRow {
                                            label: "Waiting Timeout",
                                            value: cfg.expiration_seconds.map(|s| format!("{} min", s / 60)).unwrap_or_else(|| "15 min".to_string()),
                                        }
                                        InfoRow {
                                            label: "Hold Invoice Expiry",
                                            value: cfg.hold_invoice_expiration_window.map(|s| format!("{} min", s / 60)).unwrap_or_else(|| "—".to_string()),
                                        }
                                        InfoRow {
                                            label: "Payout Invoice Window",
                                            value: cfg.invoice_expiration_window.map(|s| format!("{} min", s / 60)).unwrap_or_else(|| "—".to_string()),
                                        }
                                        InfoRow {
                                            label: "CLTV Delta / Safety Margin",
                                            value: format!(
                                                "{} / {} blocks",
                                                cfg.hold_invoice_cltv_delta.map(|b| b.to_string()).unwrap_or_else(|| "—".to_string()),
                                                cfg.escrow_deadline_margin_blocks.map(|b| b.to_string()).unwrap_or_else(|| "—".to_string()),
                                            ),
                                        }
                                        InfoRow {
                                            label: "Proof of Work (Active / First Contact)",
                                            value: format!(
                                                "{} bits / {} bits",
                                                cfg.pow,
                                                cfg.pow_first_contact.unwrap_or(cfg.pow),
                                            ),
                                        }
                                    }

                                    // Accepted currencies
                                    div { class: "pt-3 border-t border-border/60 space-y-2",
                                        span { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground block",
                                            "Accepted Currencies"
                                        }
                                        if cfg.fiat_currencies_accepted.is_empty() {
                                            span { class: "inline-block px-2.5 py-1 rounded-full text-xs bg-muted text-muted-foreground",
                                                "All fiat currencies accepted"
                                            }
                                        } else {
                                            div { class: "flex flex-wrap gap-1.5",
                                                for curr in cfg.fiat_currencies_accepted.iter() {
                                                    span {
                                                        key: "{curr}",
                                                        class: if nostrblue_mostro::scruple::is_scruple_currency(curr) {
                                                            "px-2.5 py-0.5 rounded-full text-xs font-semibold bg-teal-500/15 text-teal-700 dark:text-teal-300 border border-teal-500/30"
                                                        } else {
                                                            "px-2.5 py-0.5 rounded-full text-xs font-medium bg-muted text-foreground"
                                                        },
                                                        "{curr}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                // 3. Escrow, Bonds & Anti-Triangulation Policy
                                section { class: "rounded-2xl border border-border bg-card p-5 space-y-3",
                                    div { class: "flex items-center gap-2",
                                        ShieldIcon { class: "w-4 h-4 text-primary".to_string() }
                                        h3 { class: "text-sm font-semibold text-foreground", "Escrow, Bonds & Safety" }
                                    }
                                    div { class: "space-y-2 text-xs",
                                        InfoRow {
                                            label: "Escrow Mode",
                                            value: if escrow_mode.eq_ignore_ascii_case("cashu") {
                                                "Cashu 2-of-3 P2PK".to_string()
                                            } else {
                                                "Lightning Hold Invoices".to_string()
                                            },
                                        }
                                        if !lnd_networks.is_empty() {
                                            InfoRow { label: "Bitcoin Network(s)", value: lnd_networks.join(", ") }
                                        }
                                        if let Some(ref alias) = lnd_alias {
                                            InfoRow { label: "LND Alias", value: alias.clone() }
                                        }
                                        if let Some(ref ver) = lnd_version {
                                            InfoRow { label: "LND Version", value: ver.clone() }
                                        }
                                        if let Some(days) = cfg.cashu_escrow_locktime_days {
                                            InfoRow { label: "Cashu Recovery Locktime", value: format!("{days} days") }
                                        }
                                        InfoRow {
                                            label: "Anti-Abuse Bonds",
                                            value: format_bond_summary(cfg),
                                        }
                                        if cfg.bond_enabled {
                                            InfoRow {
                                                label: "Bond Claim Window",
                                                value: format!("{} days", cfg.bond_payout_claim_window_days),
                                            }
                                            if let Some(share) = cfg.bond_slash_node_share_pct {
                                                InfoRow {
                                                    label: "Slashed Bond Node Share",
                                                    value: format!("{:.1}%", share * 100.0),
                                                }
                                            }
                                        }
                                        InfoRow {
                                            label: "Payer Anti-Triangulation",
                                            value: match (cfg.payer_history_enabled, cfg.payer_declaration_required) {
                                                (_, Some(true)) => "Required before Fiat Sent".to_string(),
                                                (Some(true), _) => "Enabled (Optional)".to_string(),
                                                (Some(false), _) => "Disabled".to_string(),
                                                _ => "Not advertised".to_string(),
                                            },
                                        }
                                        if cfg.payer_history_experienced_min_trades.is_some()
                                            || cfg.payer_history_experienced_min_days.is_some()
                                        {
                                            InfoRow {
                                                label: "Experienced Payer Threshold",
                                                value: format!(
                                                    "{} trades · {} days",
                                                    cfg.payer_history_experienced_min_trades
                                                        .map(|n| format!("≥ {n}"))
                                                        .unwrap_or_else(|| "—".to_string()),
                                                    cfg.payer_history_experienced_min_days
                                                        .map(|d| format!("≥ {d}"))
                                                        .unwrap_or_else(|| "—".to_string()),
                                                ),
                                            }
                                        }
                                        if let Some(ref serbero) = cfg.serbero {
                                            InfoRow {
                                                label: "Serbero Assistant",
                                                value: format_npub_short(serbero),
                                            }
                                        }
                                    }

                                    if !cashu_mints.is_empty() {
                                        div { class: "pt-3 border-t border-border/60 space-y-1.5",
                                            span { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground flex items-center gap-1.5",
                                                WalletIcon { class: "w-3.5 h-3.5".to_string() }
                                                "Accepted Cashu Mints"
                                            }
                                            for m in cashu_mints.iter() {
                                                code {
                                                    key: "{m}",
                                                    class: "block text-[11px] font-mono text-muted-foreground truncate",
                                                    "{m}"
                                                }
                                            }
                                        }
                                    }

                                    if cfg.reputation_issuer.is_some() || !cfg.reputation_import_issuers.is_empty() {
                                        div { class: "pt-3 border-t border-border/60 space-y-2",
                                            span { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground block",
                                                "Portable Reputation Trust Issuers"
                                            }
                                            if let Some(ref issuer) = cfg.reputation_issuer {
                                                div { class: "flex items-center justify-between gap-2 text-xs",
                                                    span { class: "text-muted-foreground", "Export Issuer" }
                                                    div { class: "flex items-center gap-1.5 min-w-0",
                                                        code {
                                                            class: "font-mono text-foreground truncate",
                                                            title: "{issuer}",
                                                            "{format_npub_short(issuer)}"
                                                        }
                                                        CopyButton {
                                                            value: issuer.clone(),
                                                            class: "px-1.5 py-0.5 border border-border rounded text-[10px]".to_string(),
                                                        }
                                                    }
                                                }
                                            }
                                            if !cfg.reputation_import_issuers.is_empty() {
                                                div { class: "space-y-1",
                                                    span { class: "text-[11px] text-muted-foreground block",
                                                        "Accepted Import Issuers ({cfg.reputation_import_issuers.len()})"
                                                    }
                                                    div { class: "flex flex-wrap gap-1.5",
                                                        for iss in cfg.reputation_import_issuers.iter() {
                                                            span {
                                                                key: "{iss}",
                                                                class: "px-2 py-0.5 rounded-full border border-border bg-muted/40 text-[11px] font-mono text-foreground",
                                                                title: "{iss}",
                                                                "{format_npub_short(iss)}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    if let Some(ref uris) = lnd_uris {
                                        div { class: "pt-3 border-t border-border/60 space-y-1",
                                            span { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground block",
                                                "LND Node URI"
                                            }
                                            code { class: "block text-[11px] font-mono text-muted-foreground break-all",
                                                "{uris}"
                                            }
                                        }
                                    }
                                }
                            }

                            // 4. Live Exchange Rates Freshness & Daemon Relays Grid
                            div { class: "grid grid-cols-1 md:grid-cols-2 gap-4",
                                // Daemon Quote Feed (`mostro-rates` kind 30078)
                                section { class: "rounded-2xl border border-border bg-card p-5 space-y-3",
                                    div { class: "flex items-center justify-between gap-2",
                                        div { class: "flex items-center gap-2",
                                            ArrowsExchangeIcon { class: "w-4 h-4 text-primary".to_string() }
                                            h3 { class: "text-sm font-semibold text-foreground",
                                                "Daemon Exchange Rates"
                                            }
                                        }
                                        span {
                                            class: if rates_fresh {
                                                "px-2 py-0.5 rounded-full text-[11px] font-semibold bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
                                            } else if rates_ts > 0 {
                                                "px-2 py-0.5 rounded-full text-[11px] font-semibold bg-amber-500/15 text-amber-700 dark:text-amber-300"
                                            } else {
                                                "px-2 py-0.5 rounded-full text-[11px] font-medium bg-muted text-muted-foreground"
                                            },
                                            if rates_fresh {
                                                "Live (kind 30078)"
                                            } else if rates_ts > 0 {
                                                "Stale"
                                            } else {
                                                "Fallback Feed"
                                            }
                                        }
                                    }
                                    div { class: "space-y-2 text-xs",
                                        InfoRow {
                                            label: "Quoted Currencies",
                                            value: if rates_count > 0 {
                                                format!("{rates_count} fiat pairs")
                                            } else {
                                                "Awaiting daemon quote".to_string()
                                            },
                                        }
                                        if let Some(usd) = btc_usd {
                                            InfoRow {
                                                label: "BTC / USD Quote",
                                                value: format!("${usd:.2}"),
                                            }
                                        }
                                        if let Some(eur) = btc_eur {
                                            InfoRow {
                                                label: "BTC / EUR Quote",
                                                value: format!("€{eur:.2}"),
                                            }
                                        }
                                        InfoRow {
                                            label: "Last Authenticated Update",
                                            value: if rates_ts > 0 {
                                                format_relative_time_or(rates_ts, "just now")
                                            } else {
                                                "Not yet received".to_string()
                                            },
                                        }
                                    }
                                    p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                        "Signed kind-30078 quotes from this daemon take precedence for 15 minutes before falling back to Yadio and CoinGecko."
                                    }
                                }

                                // Live Daemon Relays Card
                                section { class: "rounded-2xl border border-border bg-card p-5 space-y-3",
                                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                                        div { class: "flex items-center gap-2",
                                            GlobeIcon { class: "w-4 h-4 text-primary".to_string() }
                                            h3 { class: "text-sm font-semibold text-foreground",
                                                "Daemon Relays ({connected_relay_count}/{cfg.relays.len()})"
                                            }
                                        }
                                        div { class: "flex items-center gap-2",
                                            if connected_relay_count < cfg.relays.len() && !cfg.relays.is_empty() {
                                                button {
                                                    r#type: "button",
                                                    class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-border text-[11px] font-medium hover:bg-accent transition cursor-pointer disabled:opacity-50",
                                                    disabled: reconnecting_relay.read().is_some(),
                                                    onclick: {
                                                        let urls = all_relays_vec.clone();
                                                        move |_| {
                                                            let urls = urls.clone();
                                                            reconnecting_relay.set(Some("__all__".to_string()));
                                                            spawn(async move {
                                                                if let Some(c) = nostr_client::get_client() {
                                                                    crate::stores::relay::specialty::ensure_p2p_relays_connected_for(
                                                                        &c, &urls,
                                                                    )
                                                                    .await;
                                                                }
                                                                reconnecting_relay.set(None);
                                                            });
                                                        }
                                                    },
                                                    RefreshIcon { class: "w-3 h-3".to_string() }
                                                    "Reconnect"
                                                }
                                            }
                                            Link {
                                                to: crate::route_paths::settings_mostro(),
                                                class: "inline-flex items-center gap-0.5 text-xs font-medium text-primary hover:underline",
                                                "Edit in Settings"
                                                ChevronRightAltIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                        }
                                    }
                                    div { class: "space-y-1.5",
                                        for relay in cfg.relays.iter() {
                                            {
                                                let canon = canonical_relay_url(relay);
                                                let status = statuses_snap.get(&canon).copied();
                                                let (dot_cls, status_label, label_cls) = relay_status_visual(status);
                                                let is_connected = status == Some(RelayStatus::Connected);
                                                let is_busy = reconnecting_relay.read().as_deref() == Some(canon.as_str())
                                                    || reconnecting_relay.read().as_deref() == Some("__all__");
                                                let relay_for_btn = relay.clone();
                                                let canon_for_btn = canon.clone();
                                                rsx! {
                                                    div {
                                                        key: "{canon}",
                                                        class: "flex items-center justify-between gap-2 px-3 py-2 rounded-xl border border-border bg-muted/30 text-xs",
                                                        div { class: "flex items-center gap-2 min-w-0 flex-1",
                                                            span { class: "w-2 h-2 rounded-full shrink-0 {dot_cls}" }
                                                            span {
                                                                class: "font-mono text-foreground truncate",
                                                                title: "{relay}",
                                                                "{relay}"
                                                            }
                                                        }
                                                        div { class: "flex items-center gap-2 shrink-0",
                                                            span { class: "text-[11px] font-medium {label_cls}",
                                                                "{status_label}"
                                                            }
                                                            if !is_connected {
                                                                button {
                                                                    r#type: "button",
                                                                    class: "px-2 py-0.5 rounded-md border border-border bg-background hover:bg-accent text-[11px] font-medium transition cursor-pointer disabled:opacity-50",
                                                                    disabled: is_busy,
                                                                    onclick: move |_| {
                                                                        let url = relay_for_btn.clone();
                                                                        let key = canon_for_btn.clone();
                                                                        reconnecting_relay.set(Some(key));
                                                                        spawn(async move {
                                                                            if let Some(c) = nostr_client::get_client() {
                                                                                crate::stores::relay::specialty::ensure_p2p_relays_connected_for(
                                                                                    &c,
                                                                                    &[url],
                                                                                )
                                                                                .await;
                                                                            }
                                                                            reconnecting_relay.set(None);
                                                                        });
                                                                    },
                                                                    if is_busy { "…" } else { "Retry" }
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

                            // 5. Your Reputation Summary + Portable Reputation Card
                            section { class: "rounded-2xl border border-border bg-card p-5 space-y-3",
                                div { class: "flex items-center justify-between gap-2 flex-wrap",
                                    div { class: "flex items-center gap-2",
                                        AwardIcon { class: "w-4 h-4 text-primary".to_string() }
                                        h3 { class: "text-sm font-semibold text-foreground",
                                            "Your Reputation on This Daemon"
                                        }
                                    }
                                    span { class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full text-[11px] font-medium bg-muted text-muted-foreground",
                                        LockIcon { class: "w-3 h-3".to_string() }
                                        if privacy_mode { "Full Privacy Mode" } else { "Reputation Mode" }
                                    }
                                }
                                if privacy_mode {
                                    p { class: "text-xs text-muted-foreground",
                                        "Full Privacy Mode uses a fresh unlinkable trade key on every order. Switch to Reputation Mode in Mostro Settings to accumulate or port ratings."
                                    }
                                } else if let Some(ref rep) = own_rep {
                                    div { class: "grid grid-cols-3 gap-3",
                                        div { class: "rounded-xl border border-border bg-muted/30 p-3 text-center",
                                            div { class: "flex items-center justify-center gap-1 text-lg font-bold tabular-nums text-foreground",
                                                StarFilledIcon { class: "w-4 h-4 text-amber-500".to_string() }
                                                "{rep.rating:.2}"
                                            }
                                            p { class: "text-[11px] text-muted-foreground mt-0.5", "Average Rating" }
                                        }
                                        div { class: "rounded-xl border border-border bg-muted/30 p-3 text-center",
                                            p { class: "text-lg font-bold tabular-nums text-foreground", "{rep.reviews}" }
                                            p { class: "text-[11px] text-muted-foreground mt-0.5", "Total Reviews" }
                                        }
                                        div { class: "rounded-xl border border-border bg-muted/30 p-3 text-center",
                                            p { class: "text-lg font-bold tabular-nums text-foreground", "{rep.operating_days}d" }
                                            p { class: "text-[11px] text-muted-foreground mt-0.5", "Active Days" }
                                        }
                                    }
                                } else {
                                    p { class: "text-xs text-muted-foreground",
                                        "No reputation ratings recorded on this daemon yet. Complete trades in Reputation Mode to build your score."
                                    }
                                }
                            }

                            ReputationPortabilityCard {}

                            if *trust_sheet_open.read() {
                                ProfileTrustSheet {
                                    open: trust_sheet_open,
                                    pubkey_hex: cfg.pubkey.clone(),
                                    display_name: display_name.clone(),
                                    ore_stats,
                                }
                            }
                        }
                    }
                }
            } else {
                div { class: "max-w-xl mx-auto px-4 py-14",
                    div { class: "rounded-2xl border border-border bg-card p-8 text-center space-y-3",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface mx-auto flex items-center justify-center",
                            ShieldIcon { class: "w-7 h-7 text-primary".to_string() }
                        }
                        h2 { class: "text-lg font-bold text-foreground", "No Mostro Daemon Selected" }
                        p { class: "text-sm text-muted-foreground",
                            "Choose a Mostro escrow daemon to inspect its limits, fees, relays, and live subsystem health."
                        }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-2 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-sm font-semibold hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| show_discovery.set(true),
                            ArrowsExchangeIcon { class: "w-4 h-4".to_string() }
                            "Discover Daemons"
                        }
                    }
                }
            }

            if *show_discovery.read() {
                DaemonDiscoveryModal {
                    on_close: move |_| show_discovery.set(false),
                    on_daemon_selected: move |_| show_discovery.set(false),
                }
            }
        }
    }
}

#[component]
fn InfoRow(label: &'static str, value: String) -> Element {
    rsx! {
        div { class: "flex items-center justify-between gap-3 py-1 border-b border-border/40 last:border-b-0",
            span { class: "text-muted-foreground", "{label}" }
            span { class: "font-medium text-foreground text-right font-mono tabular-nums", "{value}" }
        }
    }
}

fn format_bond_summary(cfg: &mostro::MostroNodeConfig) -> String {
    if !cfg.bond_enabled {
        return "Disabled".to_string();
    }
    let pct = cfg
        .bond_amount_pct
        .map(|p| format!("{:.1}%", p * 100.0))
        .unwrap_or_default();
    let min_b = cfg
        .bond_base_amount_sats
        .map(|s| format!("min {s} sats"))
        .unwrap_or_default();
    let applies = cfg
        .bond_apply_to
        .clone()
        .unwrap_or_else(|| "both".to_string());
    format!("Enabled ({pct} {min_b}, {applies})")
        .replace("( ", "(")
        .replace("  ", " ")
}
