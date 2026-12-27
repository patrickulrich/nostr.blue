use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, KeyIcon, RefreshIcon, SearchIcon, ShieldIcon, XIcon,
};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::mostro::daemon_health_badge::DaemonHealthBadge;
use crate::components::mostro::use_mostro_back_dismiss;
use crate::components::{Modal, UserAvatar, WotAuthorCue};
use crate::stores::mostro::{
    self, discover_daemons, health_store, parse_node_pubkey, switch_active_daemon,
    switch_to_daemon_with_force, DiscoveredDaemon, MostroNodeConfig, MOSTRO_NODE_CONFIG,
};
use crate::utils::format::{format_npub_short, format_sats_with_separator};
use dioxus::prelude::*;
use nostrblue_mostro::health::HealthStatus;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DaemonFilter {
    All,
    Trusted,
    Cashu,
    XslReady,
    Healthy,
}

#[component]
pub fn DaemonDiscoveryModal(
    on_close: EventHandler<()>,
    on_daemon_selected: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    let mut is_loading = use_signal(|| true);
    let mut discovered_daemons = use_signal(Vec::<DiscoveredDaemon>::new);
    let mut error_message = use_signal(|| Option::<String>::None);
    let mut selected_pubkey = use_signal(|| Option::<String>::None);
    let mut is_switching = use_signal(|| false);
    let mut confirm_force_switch = use_signal(|| false);
    let mut active_filter = use_signal(|| DaemonFilter::All);
    let mut search_query = use_signal(String::new);
    let mut show_custom_connect = use_signal(|| false);
    let mut custom_pubkey = use_signal(String::new);
    let mut custom_relays =
        use_signal(|| crate::relay::p2p_urls::MOSTRO_DEFAULT_RELAYS.join(", "));
    let stale = crate::hooks::use_stale_guard();

    use_mostro_back_dismiss(
        !*is_switching.read(),
        EventHandler::new(move |_| {
            if !*is_switching.read() {
                let _ = stale.bump();
                on_close.call(());
            }
        }),
    );

    let mut run_discovery = move || {
        let stamp = stale.bump();
        is_loading.set(true);
        error_message.set(None);
        spawn(async move {
            match discover_daemons().await {
                Ok(daemons) => {
                    if !stale.is_stale(stamp) {
                        discovered_daemons.set(daemons);
                        is_loading.set(false);
                    }
                }
                Err(e) => {
                    if !stale.is_stale(stamp) {
                        error_message.set(Some(format!("Failed to discover daemons: {e}")));
                        is_loading.set(false);
                    }
                }
            }
        });
    };

    use_effect(move || {
        run_discovery();
    });

    let current_pubkey = use_memo(move || {
        MOSTRO_NODE_CONFIG
            .read()
            .as_ref()
            .map(|c| c.pubkey.clone())
            .unwrap_or_default()
    });
    let active_trade_count = mostro::active_trades_for_daemon().len();
    let unclaimed_bond_count = mostro::all_trades_for_daemon()
        .into_iter()
        .filter(|t| t.status.is_terminal() && t.needs_bond_payout && !t.bond_payout_accepted)
        .count();
    let has_active_guard = active_trade_count > 0 || unclaimed_bond_count > 0;

    let mut on_switch = move |pk: String, force: bool| {
        if has_active_guard && !force {
            confirm_force_switch.set(true);
            return;
        }
        is_switching.set(true);
        error_message.set(None);
        let pk_clone = pk.clone();
        spawn(async move {
            let daemon = {
                let daemons = discovered_daemons.read();
                daemons.iter().find(|d| d.pubkey == pk_clone).cloned()
            };
            let daemon = match daemon {
                Some(d) => d,
                None => {
                    error_message.set(Some("Daemon not found in results".to_string()));
                    is_switching.set(false);
                    return;
                }
            };
            match switch_to_daemon_with_force(&daemon, force).await {
                Ok(()) => {
                    let toast = consume_toast();
                    toast.info(
                        "Daemon switched".to_string(),
                        ToastOptions::new().duration(Duration::from_secs(2)),
                    );
                    is_switching.set(false);
                    confirm_force_switch.set(false);
                    on_daemon_selected.call(());
                    on_close.call(());
                }
                Err(e) => {
                    error_message.set(Some(format!("Failed to switch: {e}")));
                    is_switching.set(false);
                }
            }
        });
    };

    let mut on_connect_custom = move |force: bool| {
        let raw_pk = custom_pubkey.read().trim().to_string();
        let parsed_pk = match parse_node_pubkey(&raw_pk) {
            Ok(pk) => pk,
            Err(e) => {
                error_message.set(Some(format!("Invalid daemon pubkey: {e}")));
                return;
            }
        };
        let relays: Vec<String> = custom_relays
            .read()
            .split([',', '\n'])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let relays = match mostro::discovery::validate_daemon_relays(&relays) {
            Ok(valid) => valid,
            Err(e) => {
                error_message.set(Some(e));
                return;
            }
        };
        if has_active_guard && !force {
            confirm_force_switch.set(true);
            return;
        }
        let target = match MostroNodeConfig::new(
            parsed_pk.to_hex(),
            relays,
            Some("Custom Daemon".to_string()),
        ) {
            Ok(cfg) => cfg,
            Err(e) => {
                error_message.set(Some(e));
                return;
            }
        };
        is_switching.set(true);
        error_message.set(None);
        spawn(async move {
            match switch_active_daemon(target, None, force).await {
                Ok(()) => {
                    let toast = consume_toast();
                    toast.info(
                        "Connected to custom daemon".to_string(),
                        ToastOptions::new().duration(Duration::from_secs(2)),
                    );
                    is_switching.set(false);
                    confirm_force_switch.set(false);
                    on_daemon_selected.call(());
                    on_close.call(());
                }
                Err(e) => {
                    error_message.set(Some(format!("Failed to connect: {e}")));
                    is_switching.set(false);
                }
            }
        });
    };

    let query_lower = search_query.read().trim().to_ascii_lowercase();
    let filter_mode = *active_filter.read();
    let now_secs = crate::platform::timestamp::now_secs() as i64;
    let filtered_daemons: Vec<DiscoveredDaemon> = discovered_daemons
        .read()
        .iter()
        .filter(|d| {
            let matches_filter = match filter_mode {
                DaemonFilter::All => true,
                DaemonFilter::Trusted => d.is_trusted,
                DaemonFilter::Cashu => {
                    d.info
                        .escrow_mode
                        .as_deref()
                        .is_some_and(|m| m.eq_ignore_ascii_case("cashu"))
                        || !d.info.cashu_mint_urls.is_empty()
                }
                DaemonFilter::XslReady => {
                    d.info.fiat_currencies_accepted.is_empty()
                        || d.info
                            .fiat_currencies_accepted
                            .iter()
                            .any(|c| nostrblue_mostro::scruple::is_scruple_currency(c))
                }
                DaemonFilter::Healthy => health_store::get_health(&d.pubkey).is_some_and(|h| {
                    !h.is_expired(now_secs) && !h.maintenance_mode && h.status == HealthStatus::Ok
                }),
            };
            if !matches_filter {
                return false;
            }
            if query_lower.is_empty() {
                return true;
            }
            let profile_name = crate::stores::profiles::get_profile(&d.pubkey)
                .and_then(|m| m.display_name.or(m.name))
                .unwrap_or_default()
                .to_ascii_lowercase();
            let region = d.community_label.unwrap_or_default().to_ascii_lowercase();
            let alias = d
                .info
                .lnd_node_alias
                .as_deref()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let instance = d
                .info
                .instance_name
                .as_deref()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let currencies_match = d
                .info
                .fiat_currencies_accepted
                .iter()
                .any(|c| c.to_ascii_lowercase().contains(&query_lower));
            d.pubkey.to_ascii_lowercase().contains(&query_lower)
                || profile_name.contains(&query_lower)
                || region.contains(&query_lower)
                || alias.contains(&query_lower)
                || instance.contains(&query_lower)
                || currencies_match
        })
        .cloned()
        .collect();

    rsx! {
        Modal {
            open: open,
            size: ModalSize::Lg,
            class: "max-h-[85vh] flex flex-col".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                if !*is_switching.read() {
                    let _ = stale.bump();
                    on_close.call(());
                }
            })),
            // Modal header
            div { class: "px-5 py-4 border-b border-border flex items-center justify-between gap-2 shrink-0",
                div {
                    DialogTitle { class: "text-base font-bold text-foreground",
                        "Discover Mostro Daemons"
                    }
                    p { class: "text-xs text-muted-foreground mt-0.5",
                        "Discovered via kind 38385 info & kind 38389 health heartbeats."
                    }
                }
                div { class: "flex items-center gap-1.5 shrink-0",
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer disabled:opacity-50",
                        title: "Refresh discovery",
                        aria_label: "Refresh daemon list",
                        disabled: *is_loading.read(),
                        onclick: move |_| run_discovery(),
                        RefreshIcon { class: "w-4 h-4".to_string() }
                    }
                    if !*is_switching.read() {
                        button {
                            r#type: "button",
                            class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            aria_label: "Close modal",
                            onclick: move |_| {
                                let _ = stale.bump();
                                on_close.call(());
                            },
                            XIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
            }

            // Search, Filter Pills & Custom Connect Toggle
            div { class: "px-5 py-3 border-b border-border/70 bg-muted/20 space-y-2.5 shrink-0",
                div { class: "flex items-center gap-2",
                    div { class: "relative flex-1",
                        SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                        input {
                            r#type: "search",
                            class: "w-full pl-9 pr-3 py-1.5 rounded-xl bg-background border border-border text-xs text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            placeholder: "Filter by name, currency (USD, EUR, XSL), region, or pubkey…",
                            value: "{search_query}",
                            oninput: move |e| search_query.set(e.value()),
                        }
                    }
                    button {
                        r#type: "button",
                        class: if *show_custom_connect.read() {
                            "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-semibold bg-primary/12 text-primary border border-primary/35 transition cursor-pointer shrink-0"
                        } else {
                            "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-medium border border-border bg-background hover:bg-accent text-foreground transition cursor-pointer shrink-0"
                        },
                        onclick: move |_| {
                            let next = !*show_custom_connect.read();
                            show_custom_connect.set(next);
                            confirm_force_switch.set(false);
                        },
                        KeyIcon { class: "w-3.5 h-3.5".to_string() }
                        "Custom npub"
                    }
                }
                div { class: "flex items-center gap-1.5 flex-wrap",
                    for (mode, label) in [
                        (DaemonFilter::All, "All"),
                        (DaemonFilter::Trusted, "Trusted"),
                        (DaemonFilter::Healthy, "Healthy"),
                        (DaemonFilter::Cashu, "Cashu Escrow"),
                        (DaemonFilter::XslReady, "XSL Ready"),
                    ] {
                        {
                            let is_active_pill = filter_mode == mode;
                            rsx! {
                                button {
                                    key: "{label}",
                                    r#type: "button",
                                    class: if is_active_pill {
                                        "px-2.5 py-1 rounded-full text-xs font-semibold bg-foreground text-background transition cursor-pointer"
                                    } else {
                                        "px-2.5 py-1 rounded-full text-xs font-medium bg-background border border-border text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                    },
                                    onclick: move |_| active_filter.set(mode),
                                    "{label}"
                                }
                            }
                        }
                    }
                }
            }

            // Scrollable Body
            div { class: "p-5 overflow-y-auto scrollbar-styled flex-1 space-y-3",
                if has_active_guard {
                    div { class: "flex items-start gap-2.5 bg-amber-500/10 border border-amber-500/30 rounded-xl p-3 text-xs text-amber-800 dark:text-amber-300",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                        span {
                            "You have {active_trade_count} active trade(s) and {unclaimed_bond_count} unclaimed bond payout(s) on your current daemon. Background monitoring continues for active trades across daemons, while the Order Book and new orders will target the newly selected daemon."
                        }
                    }
                }
                if let Some(msg) = error_message.read().as_ref() {
                    div { class: "bg-destructive/10 border border-destructive/30 rounded-xl p-3.5 flex items-center justify-between gap-3",
                        p { class: "text-xs text-destructive font-medium", "{msg}" }
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 text-xs font-medium rounded-lg border border-destructive/40 hover:bg-destructive/10 shrink-0 cursor-pointer",
                            onclick: move |_| run_discovery(),
                            "Retry"
                        }
                    }
                }

                // Direct Custom Daemon Entry
                if *show_custom_connect.read() {
                    div { class: "rounded-2xl border border-primary/35 bg-primary/5 p-4 space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-xs font-semibold text-foreground",
                                "Connect Directly to a Custom Mostro Daemon"
                            }
                            span { class: "text-[11px] text-muted-foreground", "npub or 64-hex" }
                        }
                        div { class: "space-y-2",
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono",
                                placeholder: "npub1... or 64-char hex daemon pubkey",
                                value: "{custom_pubkey}",
                                oninput: move |e| {
                                    custom_pubkey.set(e.value());
                                    error_message.set(None);
                                },
                                disabled: *is_switching.read(),
                            }
                            input {
                                r#type: "text",
                                class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono",
                                placeholder: "wss://relay.mostro.network, wss://nos.lol",
                                value: "{custom_relays}",
                                oninput: move |e| {
                                    custom_relays.set(e.value());
                                    error_message.set(None);
                                },
                                disabled: *is_switching.read(),
                            }
                            div { class: "flex justify-end gap-2",
                                if *confirm_force_switch.read() && selected_pubkey.read().is_none() {
                                    button {
                                        r#type: "button",
                                        class: "px-3.5 py-1.5 rounded-xl bg-amber-600 hover:bg-amber-700 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                                        disabled: *is_switching.read(),
                                        onclick: move |_| on_connect_custom(true),
                                        if *is_switching.read() { "Connecting…" } else { "Switch Anyway" }
                                    }
                                } else {
                                    button {
                                        r#type: "button",
                                        class: "px-3.5 py-1.5 rounded-xl bg-primary hover:bg-primary/90 text-primary-foreground text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                                        disabled: *is_switching.read() || custom_pubkey.read().trim().is_empty(),
                                        onclick: move |_| {
                                            selected_pubkey.set(None);
                                            on_connect_custom(false);
                                        },
                                        if *is_switching.read() { "Connecting…" } else { "Connect Daemon" }
                                    }
                                }
                            }
                        }
                    }
                }

                if *is_loading.read() {
                    div { class: "space-y-3 py-2",
                        for i in 0..3 {
                            div {
                                key: "skel-{i}",
                                class: "rounded-2xl border border-border bg-card p-4 animate-pulse space-y-2.5",
                                div { class: "flex items-center gap-3",
                                    div { class: "w-10 h-10 rounded-full bg-muted shrink-0" }
                                    div { class: "space-y-1.5 flex-1",
                                        div { class: "h-4 w-36 bg-muted rounded" }
                                        div { class: "h-3 w-56 bg-muted rounded" }
                                    }
                                }
                                div { class: "h-3 w-2/3 bg-muted rounded" }
                            }
                        }
                    }
                } else if filtered_daemons.is_empty() {
                    div { class: "rounded-2xl border border-border bg-muted/20 text-center py-10 px-4 space-y-2.5",
                        ShieldIcon { class: "w-8 h-8 text-muted-foreground/60 mx-auto".to_string() }
                        h4 { class: "text-sm font-semibold text-foreground",
                            if discovered_daemons.read().is_empty() {
                                "No daemons discovered"
                            } else {
                                "No daemons match your filters"
                            }
                        }
                        p { class: "text-muted-foreground text-xs max-w-sm mx-auto",
                            if discovered_daemons.read().is_empty() {
                                "No Mostro daemon kind-38385 events were found on current relays. Retry discovery or enter a custom daemon npub above."
                            } else {
                                "Try clearing your search or switching back to All daemons."
                            }
                        }
                        if !discovered_daemons.read().is_empty() {
                            button {
                                r#type: "button",
                                class: "px-3.5 py-1.5 text-xs font-semibold rounded-xl border border-border bg-background hover:bg-accent transition cursor-pointer",
                                onclick: move |_| {
                                    search_query.set(String::new());
                                    active_filter.set(DaemonFilter::All);
                                },
                                "Reset Filters"
                            }
                        }
                    }
                } else {
                    div {
                        role: "radiogroup",
                        aria_label: "Discovered Mostro daemons",
                        class: "space-y-2.5",
                        for daemon in filtered_daemons.iter() {
                            {
                                let pk = daemon.pubkey.clone();
                                let is_active = *current_pubkey.read() == daemon.pubkey;
                                let is_selected = selected_pubkey.read().as_ref() == Some(&daemon.pubkey);
                                let profile = crate::stores::profiles::get_profile_tracked(&daemon.pubkey);
                                let profile_name = profile
                                    .as_ref()
                                    .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
                                    .filter(|n| !n.trim().is_empty());
                                let display_name = profile_name
                                    .or_else(|| daemon.community_label.map(|s| s.to_string()))
                                    .or_else(|| daemon.info.instance_name.clone())
                                    .or_else(|| daemon.info.lnd_node_alias.clone())
                                    .unwrap_or_else(|| format_npub_short(&daemon.pubkey));
                                let profile_picture = profile.and_then(|m| m.picture);

                                let fee_str = daemon
                                    .info
                                    .fee
                                    .map(|f| format!("{:.2}% fee", f * 100.0))
                                    .unwrap_or_else(|| "Unknown fee".to_string());
                                let currencies_str = if daemon.info.fiat_currencies_accepted.is_empty() {
                                    "All currencies".to_string()
                                } else {
                                    daemon.info.fiat_currencies_accepted.join(", ")
                                };
                                let escrow_label = match daemon.info.escrow_mode.as_deref() {
                                    Some(m) if m.eq_ignore_ascii_case("cashu") => "Cashu",
                                    _ => "Lightning",
                                };
                                let is_legacy_v1 = daemon.has_info_event && daemon.info.is_legacy_v1();
                                let xsl_ready = daemon.info.fiat_currencies_accepted.is_empty()
                                    || daemon
                                        .info
                                        .fiat_currencies_accepted
                                        .iter()
                                        .any(|c| nostrblue_mostro::scruple::is_scruple_currency(c));
                                let non_mainnet: Vec<&str> = daemon
                                    .info
                                    .lnd_networks
                                    .iter()
                                    .filter(|n| !n.eq_ignore_ascii_case("mainnet"))
                                    .map(|s| s.as_str())
                                    .collect();
                                let order_count = daemon.order_count;
                                let order_suffix = if order_count == 1 { "" } else { "s" };

                                let card_cls = if is_legacy_v1 {
                                    "w-full text-left rounded-2xl border border-border bg-muted/30 p-4 opacity-60 cursor-not-allowed"
                                } else if is_active {
                                    "w-full text-left rounded-2xl border-2 border-primary/50 bg-primary/5 p-4 cursor-default"
                                } else if is_selected {
                                    "w-full text-left rounded-2xl border-2 border-primary bg-primary/8 p-4 cursor-pointer transition"
                                } else {
                                    "w-full text-left rounded-2xl border border-border bg-card hover:border-primary/45 hover:bg-accent/30 p-4 cursor-pointer transition"
                                };

                                rsx! {
                                    button {
                                        key: "{pk}",
                                        r#type: "button",
                                        role: "radio",
                                        aria_checked: if is_selected || is_active { "true" } else { "false" },
                                        disabled: is_legacy_v1,
                                        class: "{card_cls}",
                                        onclick: {
                                            let pk = pk.clone();
                                            move |_| {
                                                if !is_active && !is_legacy_v1 {
                                                    selected_pubkey.set(Some(pk.clone()));
                                                    confirm_force_switch.set(false);
                                                }
                                            }
                                        },
                                        div { class: "flex items-start justify-between gap-2.5",
                                            div { class: "flex items-start gap-3 flex-1 min-w-0",
                                                UserAvatar {
                                                    picture: profile_picture,
                                                    name: display_name.clone(),
                                                    class: "w-10 h-10 rounded-full shrink-0".to_string(),
                                                    author_pubkey: Some(daemon.pubkey.clone()),
                                                }
                                                div { class: "flex-1 min-w-0",
                                                    div { class: "flex items-center gap-1.5 min-w-0",
                                                        h4 { class: "text-sm font-semibold text-foreground truncate", "{display_name}" }
                                                        if !daemon.is_trusted {
                                                            WotAuthorCue { author_pubkey: daemon.pubkey.clone() }
                                                        }
                                                    }
                                                    p {
                                                        class: "text-[11px] text-muted-foreground truncate font-mono",
                                                        title: "{daemon.pubkey}",
                                                        "{format_npub_short(&daemon.pubkey)}"
                                                    }
                                                }
                                            }
                                            // Capped to 3-4 primary status badges (no badge soup).
                                            div { class: "flex items-center gap-1.5 shrink-0 flex-wrap justify-end",
                                                if is_legacy_v1 {
                                                    span { class: "px-2 py-0.5 text-[11px] bg-destructive/15 text-destructive rounded-full font-semibold",
                                                        "v1 (Unsupported)"
                                                    }
                                                } else if daemon.info.maintenance_mode {
                                                    span { class: "px-2 py-0.5 text-[11px] bg-amber-500/15 text-amber-700 dark:text-amber-300 rounded-full font-semibold",
                                                        "Maintenance"
                                                    }
                                                } else if is_active {
                                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 text-[11px] font-semibold bg-primary/15 text-primary rounded-full",
                                                        CheckCircleIcon { class: "w-3 h-3".to_string() }
                                                        "Active"
                                                    }
                                                } else if daemon.is_trusted {
                                                    span { class: "inline-flex items-center gap-1 px-2 py-0.5 text-[11px] font-medium bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 rounded-full",
                                                        ShieldIcon { class: "w-3 h-3".to_string() }
                                                        "Trusted"
                                                    }
                                                }
                                                DaemonHealthBadge {
                                                    daemon_pubkey: daemon.pubkey.clone(),
                                                    expandable: false,
                                                }
                                                span { class: "px-2 py-0.5 text-[11px] bg-muted text-foreground rounded-full font-medium",
                                                    "{escrow_label}"
                                                }
                                            }
                                        }

                                        // Secondary structured spec line
                                        div { class: "flex flex-wrap items-center gap-x-3 gap-y-1 mt-2.5 text-xs text-muted-foreground",
                                            span { class: "font-mono tabular-nums text-foreground/85", "{fee_str}" }
                                            if let (Some(min), Some(max)) = (daemon.info.min_order_amount, daemon.info.max_order_amount) {
                                                span { class: "font-mono tabular-nums",
                                                    "{format_sats_with_separator(min)}–{format_sats_with_separator(max)} sats"
                                                }
                                            }
                                            span { class: "truncate max-w-[220px]", "{currencies_str}" }
                                            if xsl_ready {
                                                span { class: "text-teal-700 dark:text-teal-300 font-medium", "XSL" }
                                            }
                                            if !non_mainnet.is_empty() {
                                                span { class: "text-amber-700 dark:text-amber-300 font-medium",
                                                    {non_mainnet.join(", ")}
                                                }
                                            }
                                        }

                                        // Footer row
                                        div { class: "flex items-center justify-between gap-2 mt-2.5 pt-2 border-t border-border/50 text-[11px] text-muted-foreground",
                                            span { class: "tabular-nums font-medium text-foreground/85",
                                                "{order_count} open order{order_suffix}"
                                            }
                                            div { class: "flex items-center gap-2.5 min-w-0",
                                                if daemon.info.bond_enabled {
                                                    span { "Bonds on" }
                                                }
                                                if let Some(ver) = &daemon.info.mostro_version {
                                                    span { class: "font-mono", "v{ver}" }
                                                }
                                                if let Some(alias) = &daemon.info.lnd_node_alias {
                                                    span {
                                                        class: "truncate max-w-[160px]",
                                                        title: "{alias}",
                                                        "{alias}"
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

            // Footer
            div { class: "px-5 py-3.5 border-t border-border flex gap-2.5 shrink-0 bg-background/95",
                button {
                    r#type: "button",
                    class: "flex-1 px-4 py-2.5 rounded-xl border border-border bg-card hover:bg-accent text-sm font-medium transition cursor-pointer",
                    disabled: *is_switching.read(),
                    onclick: move |_| on_close.call(()),
                    "Close"
                }
                if let Some(pk) = selected_pubkey.read().clone() {
                    if *confirm_force_switch.read() {
                        button {
                            r#type: "button",
                            class: "flex-1 px-4 py-2.5 bg-amber-600 hover:bg-amber-700 text-white text-sm font-semibold rounded-xl transition cursor-pointer disabled:opacity-50",
                            disabled: *is_switching.read(),
                            onclick: move |_| on_switch(pk.clone(), true),
                            if *is_switching.read() { "Switching…" } else { "Switch Anyway" }
                        }
                    } else {
                        button {
                            r#type: "button",
                            class: "flex-1 px-4 py-2.5 bg-primary hover:bg-primary/90 text-primary-foreground text-sm font-semibold rounded-xl transition cursor-pointer disabled:opacity-50",
                            disabled: *is_switching.read(),
                            onclick: move |_| on_switch(pk.clone(), false),
                            if *is_switching.read() { "Switching…" } else { "Switch to Daemon" }
                        }
                    }
                }
            }
        }
    }
}
