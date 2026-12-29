//! Unified 52px Frosted Mostro Hub Header & Compact Back-Header.
//!
//! Compliant with `docs/ui-design-system.md`:
//! - Single 52px frosted top row (`bg-background/85 backdrop-blur-md border-b border-border/70`)
//!   with mobile drawer avatar trigger (`MobileMenuAvatarTrigger`), Mostro brandmark,
//!   active daemon switcher pill + live `DaemonHealthBadge`, BTC spot pill,
//!   unread notifications bell, and overflow menu (`PopoverBackdrop`).
//! - Scrollable Row 2 primary hub tabs (`Order Book`, `My Trades`, `Node Info`,
//!   `Activity`, and conditional `Solver` when admin keys are loaded).
//! - Compact single-row back-header mode (`back_to: Some(...)`) for detail,
//!   trade workspace, create order, and admin sub-pages.
//! - Zero raw emojis and zero redundant page-level `+ Create` buttons
//!   (the global `+` keystone launcher owns `CreateAction::P2pOrder`).

use crate::components::icons::{
    ArrowLeftIcon, ArrowsExchangeIcon, BellIcon, BitcoinIcon, CheckCircleIcon, ChevronDownIcon,
    FlagIcon, MoreHorizontalIcon, RefreshIcon, SettingsIcon, ShieldIcon, WalletIcon,
};
use crate::components::mostro::daemon_health_badge::DaemonHealthBadge;
use crate::components::{DaemonDiscoveryModal, PopoverBackdrop, PublishQueueIndicator};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::services::btc_price;
use crate::stores::mostro::{
    self, admin_keys, dispute_store, notification_store, solver_dms, trade_store,
    MOSTRO_NODE_CONFIG,
};
use crate::stores::profiles;
use crate::utils::format::truncate_pubkey;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MostroHubTab {
    OrderBook,
    MyTrades,
    NodeInfo,
    Activity,
    Solver,
    Other,
}

#[component]
pub fn MostroHeader(
    #[props(default = MostroHubTab::Other)] active_tab: MostroHubTab,
    /// When set, renders compact single-row 52px frosted back-header instead of the 2-row hub tabs.
    #[props(default)] back_to: Option<NavigationTarget>,
    #[props(default)] title: Option<String>,
    #[props(default)] subtitle: Option<String>,
    /// Optional custom handler when the user clicks the daemon switcher pill.
    /// When `None`, `MostroHeader` opens its own built-in `DaemonDiscoveryModal`.
    #[props(default)] on_open_discovery: Option<EventHandler<()>>,
    /// Optional callback invoked after switching daemons via the built-in modal.
    #[props(default)] on_daemon_switched: Option<EventHandler<()>>,
    /// Optional trailing controls in compact back-header mode.
    #[props(default)] right_extra: Option<Element>,
) -> Element {
    let nav = use_navigator();
    let toast = consume_toast();
    let mut overflow_open = use_signal(|| false);
    let mut show_discovery = use_signal(|| false);
    let mut restoring = use_signal(|| false);

    let node_cfg = MOSTRO_NODE_CONFIG.read().clone();
    let active_daemon_pk = node_cfg.as_ref().map(|c| c.pubkey.clone());
    let daemon_label = node_cfg.as_ref().map(|cfg| {
        profiles::get_profile_tracked(&cfg.pubkey)
            .and_then(|p| p.display_name.or(p.name))
            .filter(|s| !s.trim().is_empty())
            .or_else(|| mostro::find_by_pubkey(&cfg.pubkey).map(|c| c.region.to_string()))
            .or_else(|| cfg.label.clone().filter(|s| !s.trim().is_empty()))
            .unwrap_or_else(|| truncate_pubkey(&cfg.pubkey))
    });

    // Action-needed & chat unread badge math unified across active + background daemons.
    let requires_payer = node_cfg
        .as_ref()
        .and_then(|c| c.payer_declaration_required)
        .unwrap_or(false);
    let now_secs = crate::platform::timestamp::now_secs() as i64;
    let active_daemon_trades = trade_store::all_trades_for_daemon();
    let action_needed_count = active_daemon_trades
        .iter()
        .filter(|t| t.next_step(now_secs, requires_payer).is_user_action())
        .count();
    let active_daemon_chat_unread: usize = active_daemon_trades
        .iter()
        .map(|t| {
            crate::stores::mostro::chat_read_state::unread_count_for_trade(
                &t.order_id,
                t.dispute_id.as_deref(),
            )
        })
        .sum();
    let total_chat_unread = crate::stores::mostro::chat_read_state::total_unread_count();
    let other_daemon_action_needed = {
        let active_pk = active_daemon_pk.as_deref().unwrap_or("");
        trade_store::TRADES
            .read()
            .iter()
            .filter(|t| !t.daemon_pubkey.is_empty() && !t.daemon_pubkey.eq_ignore_ascii_case(active_pk))
            .any(|t| {
                let d_req = mostro::node_config::resolve_daemon_for_trade(t)
                    .ok()
                    .and_then(|d| d.config.payer_declaration_required)
                    .unwrap_or(false);
                t.next_step(now_secs, d_req).is_user_action()
            })
    };
    let other_daemon_trades_dot = other_daemon_action_needed || total_chat_unread > active_daemon_chat_unread;
    let my_trades_badge = action_needed_count.saturating_add(active_daemon_chat_unread);

    let notif_unread_active = notification_store::unread_count_for_daemon(active_daemon_pk.as_deref());
    let notif_unread_all = notification_store::unread_count_for_daemon(None);
    let other_daemon_notif_dot = notif_unread_all > notif_unread_active;
    // Strict surface ownership (`M8`): Header Bell opens `/mostro/notifications`,
    // so it reflects ONLY notification unreads; `My Trades` owns trade + chat unreads.
    let bell_unread = notif_unread_all;
    let has_admin_keys = admin_keys::try_get().is_some();
    let solver_badge_count = if has_admin_keys {
        let daemon_disputes = active_daemon_pk
            .as_deref()
            .map(dispute_store::filter_for_daemon)
            .unwrap_or_default();
        let mut distinct_open: std::collections::HashSet<String> = daemon_disputes
            .iter()
            .filter(|d| {
                matches!(
                    d.status,
                    dispute_store::DisputeStatus::Initiated
                        | dispute_store::DisputeStatus::InProgress
                )
            })
            .map(|d| d.dispute_id.clone())
            .collect();
        let terminal_dispute_ids: std::collections::HashSet<&str> = daemon_disputes
            .iter()
            .filter(|d| d.status.is_terminal())
            .map(|d| d.dispute_id.as_str())
            .collect();
        for dm in solver_dms::unacknowledged_handoffs() {
            match dm.dispute_id {
                Some(ref did) if !did.is_empty() => {
                    if !terminal_dispute_ids.contains(did.as_str()) {
                        distinct_open.insert(did.clone());
                    }
                }
                _ => {
                    distinct_open.insert(format!("dm:{}", dm.event_id));
                }
            }
        }
        distinct_open.len()
    } else {
        0
    };

    let pref_currency = crate::stores::ui::p2p_settings::default_fiat_or_usd();
    let spot_price_label = btc_price::get_btc_price(&pref_currency)
        .filter(|p| p.is_finite() && *p > 0.0)
        .map(|price| {
            let rounded = price.round() as u64;
            format!(
                "{} {}",
                nostrblue_protocol::nip99_commerce::format_int_commas(rounded),
                pref_currency
            )
        });

    let mut open_switcher = move |_| {
        if let Some(cb) = on_open_discovery {
            cb.call(());
        } else {
            show_discovery.set(true);
        }
    };

    let trigger_restore = move |_| {
        overflow_open.set(false);
        if *restoring.peek() || mostro::is_restore_in_progress() {
            return;
        }
        restoring.set(true);
        spawn(async move {
            match mostro::request_restore().await {
                Ok(()) => {
                    toast.info(
                        "Session restore requested".to_string(),
                        ToastOptions::new()
                            .description("Active orders and disputes will sync shortly.".to_string())
                            .duration(Duration::from_secs(4)),
                    );
                }
                Err(e) => {
                    toast.error(
                        "Restore failed".to_string(),
                        ToastOptions::new()
                            .description(e)
                            .duration(Duration::from_secs(5)),
                    );
                }
            }
            restoring.set(false);
        });
    };

    // Compact back-header mode for detail/workspace/composer sub-routes.
    if let Some(back_route) = back_to {
        let heading = title.unwrap_or_else(|| "Mostro".to_string());
        return rsx! {
            header { class: "sticky top-0 z-30 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2.5",
                    div { class: "flex items-center gap-2 min-w-0",
                        button {
                            r#type: "button",
                            class: "p-1.5 -ml-1 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0",
                            aria_label: "Go back",
                            onclick: move |_| {
                                if nav.can_go_back() {
                                    nav.go_back();
                                } else {
                                    let _ = nav.push(back_route.clone());
                                }
                            },
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                        div { class: "min-w-0",
                            h1 { class: "text-sm sm:text-base font-bold text-foreground truncate leading-tight",
                                "{heading}"
                            }
                            if let Some(ref sub) = subtitle {
                                p { class: "text-[11px] font-mono text-muted-foreground truncate leading-tight",
                                    "{sub}"
                                }
                            }
                        }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        div { class: "lg:hidden shrink-0",
                            PublishQueueIndicator {}
                        }
                        if let Some(extra) = right_extra {
                            {extra}
                        }
                        if let Some(ref pk) = active_daemon_pk {
                            div { class: "hidden sm:inline-flex",
                                DaemonHealthBadge {
                                    daemon_pubkey: pk.clone(),
                                    expandable: true,
                                }
                            }
                        }
                        Link {
                            to: crate::route_paths::mostro_notifications(),
                            class: "relative p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition",
                            aria_label: "Mostro activity",
                            BellIcon { class: "w-4.5 h-4.5".to_string() }
                            if bell_unread > 0 {
                                span { class: "absolute top-1 right-1 min-w-[15px] h-[15px] px-1 rounded-full bg-primary text-primary-foreground text-[9px] font-bold flex items-center justify-center tabular-nums",
                                    if bell_unread > 99 { "99+" } else { "{bell_unread}" }
                                }
                            }
                        }
                    }
                }
            }
            if *show_discovery.read() {
                DaemonDiscoveryModal {
                    on_close: move |_| show_discovery.set(false),
                    on_daemon_selected: move |_| {
                        show_discovery.set(false);
                        if let Some(cb) = on_daemon_switched {
                            cb.call(());
                        }
                    },
                }
            }
        };
    }

    // Split Mostro Hub header:
    // - Row 1: strictly 52px sticky bar (z-30, pt-safe-top lg:pt-0) matching
    //   `--mobile-shell-header-height` so the mobile warning dock docks cleanly below it.
    // - Row 2: inline scrollable hub tabs flowing directly beneath the shell
    //   warning dock (`mt-[var(--shell-warning-dock-height,0px)] lg:mt-0`) so
    //   `RelayAuthBanner` and `MostroUrgentTradeBanner` never overlap navigation.
    rsx! {
        header { class: "sticky top-0 z-30 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
            // Row 1: 52px primary bar
            div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2",
                // Left: mobile drawer avatar + brandmark
                div { class: "flex items-center gap-2 min-w-0 shrink-0",
                    div { class: "lg:hidden shrink-0",
                        MobileMenuAvatarTrigger {}
                    }
                    Link {
                        to: crate::route_paths::mostro_home(),
                        class: "inline-flex items-center gap-2 text-foreground hover:text-primary transition",
                        ArrowsExchangeIcon { class: "w-5 h-5 text-primary shrink-0".to_string() }
                        span { class: "text-base font-bold tracking-tight", "Mostro" }
                    }
                }

                // Right: publish indicator + active daemon switcher + health badge + BTC spot + bell + overflow
                div { class: "flex items-center gap-1.5 min-w-0",
                    div { class: "lg:hidden shrink-0",
                        PublishQueueIndicator {}
                    }
                    if let Some(ref label) = daemon_label {
                        button {
                            r#type: "button",
                            title: "Switch active Mostro daemon",
                            class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 border border-border/70 text-foreground hover:bg-accent transition cursor-pointer max-w-[150px] sm:max-w-[200px]",
                            onclick: open_switcher,
                            span { class: "truncate", "{label}" }
                            ChevronDownIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
                        }
                    } else {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-semibold bg-primary/12 text-primary border border-primary/35 hover:bg-primary/20 transition cursor-pointer",
                            onclick: open_switcher,
                            span { "Select Daemon" }
                        }
                    }

                    if let Some(ref pk) = active_daemon_pk {
                        div { class: "hidden sm:inline-flex shrink-0",
                            DaemonHealthBadge {
                                daemon_pubkey: pk.clone(),
                                expandable: true,
                            }
                        }
                    }

                    if let Some(ref spot) = spot_price_label {
                        span {
                            class: "hidden md:inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-mono tabular-nums bg-muted/50 text-muted-foreground border border-border/60 shrink-0",
                            title: "Live Bitcoin reference price",
                            BitcoinIcon { class: "w-3.5 h-3.5 text-amber-500 shrink-0".to_string() }
                            "{spot}"
                        }
                    }

                    Link {
                        to: crate::route_paths::mostro_notifications(),
                        class: "relative p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0",
                        aria_label: "Mostro activity and notifications",
                        BellIcon { class: "w-4.5 h-4.5".to_string() }
                        if bell_unread > 0 {
                            span { class: "absolute top-1 right-1 min-w-[15px] h-[15px] px-1 rounded-full bg-primary text-primary-foreground text-[9px] font-bold flex items-center justify-center tabular-nums",
                                if bell_unread > 99 { "99+" } else { "{bell_unread}" }
                            }
                        }
                    }

                    // Overflow menu
                    div { class: "relative shrink-0",
                        button {
                            r#type: "button",
                            class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            aria_label: "More Mostro tools",
                            onclick: move |_| overflow_open.with_mut(|o| *o = !*o),
                            MoreHorizontalIcon { class: "w-4.5 h-4.5".to_string() }
                        }
                        if *overflow_open.read() {
                            PopoverBackdrop {
                                on_close: move |_| overflow_open.set(false),
                            }
                            div { class: "absolute right-0 mt-2 w-60 rounded-2xl border border-border bg-popover text-popover-foreground shadow-xl py-1.5 z-50 text-sm",
                                button {
                                    r#type: "button",
                                    class: "w-full flex items-center gap-2.5 px-3.5 py-2 hover:bg-accent transition text-left cursor-pointer",
                                    onclick: move |evt| {
                                        overflow_open.set(false);
                                        open_switcher(evt);
                                    },
                                    ArrowsExchangeIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                    span { "Discover / Switch Daemon" }
                                }
                                Link {
                                    to: crate::route_paths::mostro_node_info(),
                                    onclick: move |_| overflow_open.set(false),
                                    class: "flex items-center gap-2.5 px-3.5 py-2 hover:bg-accent transition",
                                    ShieldIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                    span { "Node Info & Capabilities" }
                                }
                                button {
                                    r#type: "button",
                                    class: "w-full flex items-center gap-2.5 px-3.5 py-2 hover:bg-accent transition text-left cursor-pointer disabled:opacity-50",
                                    disabled: *restoring.read() || mostro::is_restore_in_progress(),
                                    onclick: trigger_restore,
                                    RefreshIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                    span {
                                        if *restoring.read() || mostro::is_restore_in_progress() {
                                            "Restoring Session…"
                                        } else {
                                            "Restore / Sync Trades"
                                        }
                                    }
                                }
                                div { class: "my-1.5 border-t border-border/70" }
                                Link {
                                    to: crate::route_paths::settings_mostro(),
                                    onclick: move |_| overflow_open.set(false),
                                    class: "flex items-center gap-2.5 px-3.5 py-2 hover:bg-accent transition",
                                    SettingsIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                    span { "Mostro Settings" }
                                }
                                Link {
                                    to: crate::route_paths::settings_payments(),
                                    onclick: move |_| overflow_open.set(false),
                                    class: "flex items-center gap-2.5 px-3.5 py-2 hover:bg-accent transition",
                                    WalletIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                                    span { "Payments & Wallets Portal" }
                                }
                                if has_admin_keys {
                                    div { class: "my-1.5 border-t border-border/70" }
                                    Link {
                                        to: crate::route_paths::mostro_admin_disputes(),
                                        onclick: move |_| overflow_open.set(false),
                                        class: "flex items-center justify-between px-3.5 py-2 hover:bg-accent transition",
                                        span { class: "inline-flex items-center gap-2.5",
                                            FlagIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                                            span { "Solver Workbench" }
                                        }
                                        if solver_badge_count > 0 {
                                            span { class: "text-xs font-semibold px-1.5 py-0.5 rounded-full bg-amber-500/15 text-amber-700 dark:text-amber-300 tabular-nums",
                                                "{solver_badge_count}"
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

        // Row 2: Inline horizontal scrollable primary navigation pills
        nav {
            aria_label: "Mostro sections",
            class: "bg-background border-b border-border/70 px-3 sm:px-4 py-2 flex items-center gap-1.5 overflow-x-auto scrollbar-hide mt-[var(--shell-warning-dock-height,0px)] lg:mt-0",
            MostroNavPill {
                to: crate::route_paths::mostro_home(),
                active: active_tab == MostroHubTab::OrderBook,
                label: "Order Book",
                badge: None,
                icon: rsx! { ArrowsExchangeIcon { class: "w-3.5 h-3.5".to_string() } },
            }
            MostroNavPill {
                to: crate::route_paths::mostro_my_trades(),
                active: active_tab == MostroHubTab::MyTrades,
                label: "My Trades",
                badge: (my_trades_badge > 0).then_some(my_trades_badge),
                dot: other_daemon_trades_dot,
                dot_title: if other_daemon_trades_dot {
                    Some("Unread chat or action needed on another monitored daemon")
                } else {
                    None
                },
                icon: rsx! { CheckCircleIcon { class: "w-3.5 h-3.5".to_string() } },
            }
            MostroNavPill {
                to: crate::route_paths::mostro_node_info(),
                active: active_tab == MostroHubTab::NodeInfo,
                label: "Node Info",
                badge: None,
                icon: rsx! { ShieldIcon { class: "w-3.5 h-3.5".to_string() } },
            }
            MostroNavPill {
                to: crate::route_paths::mostro_notifications(),
                active: active_tab == MostroHubTab::Activity,
                label: "Activity",
                badge: (notif_unread_active > 0).then_some(notif_unread_active),
                dot: other_daemon_notif_dot,
                dot_title: if other_daemon_notif_dot {
                    Some("Unread notifications on another monitored daemon")
                } else {
                    None
                },
                icon: rsx! { BellIcon { class: "w-3.5 h-3.5".to_string() } },
            }
            if has_admin_keys {
                MostroNavPill {
                    to: crate::route_paths::mostro_admin_disputes(),
                    active: active_tab == MostroHubTab::Solver,
                    label: "Solver",
                    badge: (solver_badge_count > 0).then_some(solver_badge_count),
                    icon: rsx! { FlagIcon { class: "w-3.5 h-3.5".to_string() } },
                }
            }
        }

        if *show_discovery.read() {
            DaemonDiscoveryModal {
                on_close: move |_| show_discovery.set(false),
                on_daemon_selected: move |_| {
                    show_discovery.set(false);
                    if let Some(cb) = on_daemon_switched {
                        cb.call(());
                    }
                },
            }
        }
    }
}

#[component]
fn MostroNavPill(
    to: crate::route_paths::RoutePath,
    active: bool,
    label: &'static str,
    badge: Option<usize>,
    #[props(default = false)] dot: bool,
    #[props(default)] dot_title: Option<&'static str>,
    icon: Element,
) -> Element {
    let cls = if active {
        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold bg-foreground text-background shrink-0 transition"
    } else {
        "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent shrink-0 transition"
    };
    rsx! {
        Link { to, class: "{cls}",
            {icon}
            span { "{label}" }
            if let Some(count) = badge {
                span {
                    class: if active {
                        "px-1.5 py-0.5 rounded-full text-[10px] font-bold bg-background/20 text-background tabular-nums"
                    } else {
                        "px-1.5 py-0.5 rounded-full text-[10px] font-bold bg-primary/15 text-primary tabular-nums"
                    },
                    "{count}"
                }
            }
            if dot {
                span {
                    class: if active {
                        "w-1.5 h-1.5 rounded-full bg-emerald-400 shrink-0"
                    } else {
                        "w-1.5 h-1.5 rounded-full bg-emerald-500 shrink-0"
                    },
                    title: dot_title.unwrap_or("Activity on another monitored daemon"),
                    aria_label: dot_title.unwrap_or("Activity on another monitored daemon"),
                }
            }
        }
    }
}
