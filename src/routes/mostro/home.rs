//! Mostro P2P Order Book Home Page (`/mostro`).
//!
//! Redesigned against `docs/ui-design-system.md`:
//! - Unified 52px frosted `MostroHeader` with live daemon switcher, health telemetry,
//!   BTC spot pill, and hub navigation tabs (no duplicate `+ Create` button).
//! - Taker-oriented side tabs (`All` · `Buy BTC` · `Sell BTC`) with explicit directional copy.
//! - Auto-promoted `XSL / BTC` market pill when daemon accepts `XSL` or Scruple is configured.
//! - `This Daemon | All Networks` scope toggle + `WotTogglePill` & `WotAuthorCue` on open network.
//! - Slide-over `Sheet` (`SheetSide::Right`) for advanced filters + removable active filter chips.
//! - Single source of truth (`P2P_ORDERS_CACHE` with SWR instant paint, `Rc<Vec<P2POrder>>` memo,
//!   memoized targeted relay lists, and `use_stale_guard()` on daemon switches).

use crate::components::icons::{
    AlertTriangleIcon, ArrowsExchangeIcon, BitcoinIcon, CheckCircleIcon, CloseIcon, FilterIcon,
    FlagIcon, MapPinIcon, RefreshIcon, StarFilledIcon, WalletIcon, XIcon,
};
use crate::components::mostro::TakeMostroButton;
use crate::components::{
    ClientInitializing, DaemonDiscoveryModal, P2PDepthChart, P2PDepthChartSkeleton, P2POrderCard,
    P2POrderCardSkeleton, P2POrderFilters, P2PTypeBadge, ReportModal, Sheet, SheetContent,
    SheetSide, Terms, TermsAcceptanceModal, WotAuthorCue, WotTogglePill,
};
use crate::routes::mostro::header::{MostroHeader, MostroHubTab};
use crate::routes::{MapQuery, Route};
use crate::services::{btc_price, payments::yadio};
use crate::stores::mostro::nip78 as mostro_terms;
use crate::stores::mostro::{
    ensure_node_relays_connected, parse_node_pubkey, try_get as try_get_mostro_keys,
    MOSTRO_NODE_CONFIG, MOSTRO_PRIVACY_MODE,
};
use crate::stores::social::wot_store;
use crate::stores::{
    auth_store, nostr_client,
    p2p_store::{self, OrderSortBy, P2PFilterState},
};
use crate::utils::format::format_sats_with_unit;
use crate::utils::nip69::{OrderType, P2POrder};
use dioxus::prelude::*;
use nostr::prelude::*;
use std::rc::Rc;
use std::time::Duration;

/// Taker-oriented order book side tab selection.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum OrderTab {
    #[default]
    All,
    /// User wants to Buy BTC → matches maker `OrderType::Sell` orders.
    BuyBtc,
    /// User wants to Sell BTC → matches maker `OrderType::Buy` orders.
    SellBtc,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum OrderBookView {
    #[default]
    Table,
    Cards,
}

#[component]
pub fn MostroHome() -> Element {
    let mut loading = use_signal(|| p2p_store::get_all_cached_orders().is_empty());
    let mut error = use_signal(|| None::<String>);
    let mut tab = use_signal(|| OrderTab::All);
    let mut filters = use_signal(P2PFilterState::default);
    let mut sort_by = use_signal(|| OrderSortBy::Newest);
    let mut show_filters = use_signal(|| false);
    let mut show_depth_chart = use_signal(|| false);
    let mut show_discover_modal = use_signal(|| false);
    let mut view_mode = use_signal(|| OrderBookView::Table);
    let mut wot_only = use_signal(|| false);
    let mut retrying_index_order = use_signal(|| false);
    let mut scruple_health =
        use_signal(|| Option::<nostrblue_services_api::scruple_electrum::ScrupleHealth>::None);
    let mut scruple_health_fetched = use_signal(|| false);
    let reload_guard = crate::hooks::use_stale_guard();

    let node_cfg = MOSTRO_NODE_CONFIG.read().clone();
    let daemon_pk_opt: Option<PublicKey> = node_cfg
        .as_ref()
        .and_then(|n| parse_node_pubkey(&n.pubkey).ok());
    let has_daemon_config = daemon_pk_opt.is_some();

    let mut mostro_only = use_signal(|| has_daemon_config);
    let mut user_toggled_scope = use_signal(|| false);
    use_effect(move || {
        let configured = MOSTRO_NODE_CONFIG.read().is_some();
        if configured && !*user_toggled_scope.peek() && !*mostro_only.peek() {
            mostro_only.set(true);
        }
    });

    // Memoize normalized targeted relay lists keyed on `(daemon_pubkey, nip65_updated_at)`
    // so live subscriptions stay stable across UI state updates.
    let daemon_pubkey_key = node_cfg
        .as_ref()
        .map(|n| n.pubkey.clone())
        .unwrap_or_default();
    let nip65_updated_at = node_cfg.as_ref().map(|n| n.nip65_updated_at).unwrap_or(0);
    let daemon_pubkey_key_for_memo = daemon_pubkey_key.clone();
    let relay_sets = use_memo(use_reactive!(|(daemon_pubkey_key_for_memo, nip65_updated_at)| {
        let _ = (daemon_pubkey_key_for_memo, nip65_updated_at);
        let daemon_relays: Vec<String> = MOSTRO_NODE_CONFIG
            .read()
            .as_ref()
            .map(|n| n.relays.clone())
            .unwrap_or_default();
        let mut orderbook_relays = daemon_relays.clone();
        for url in crate::stores::relay::specialty::resolve_p2p_relay_urls() {
            if !orderbook_relays.iter().any(|existing| existing == &url) {
                orderbook_relays.push(url);
            }
        }
        let mut nip65_relays = daemon_relays.clone();
        for url in crate::stores::relay::nip65::get_indexer_relay_urls() {
            if !nip65_relays.iter().any(|existing| existing == &url) {
                nip65_relays.push(url);
            }
        }
        (daemon_relays, orderbook_relays, nip65_relays)
    }));
    let (daemon_relays, orderbook_relays, nip65_relays) = relay_sets.read().clone();

    // Lazy Mostro terms check on deep-link.
    use_effect(move || {
        if !auth_store::is_authenticated() {
            return;
        }
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        if mostro_terms::P2P_TERMS_ACCEPTED.read().is_some() {
            return;
        }
        spawn(async move {
            let _ = mostro_terms::check_p2p_terms_accepted().await;
        });
    });

    // Fetch our own reputation snapshot once per (authenticated, daemon) AFTER
    // kind-38385 daemon info has hydrated so `pow_first_contact` is known.
    let mut rep_fetched_for = use_signal(|| Option::<String>::None);
    let mut info_hydrated_for = use_signal(|| Option::<String>::None);
    use_effect(move || {
        if !auth_store::is_authenticated() || !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        if *MOSTRO_PRIVACY_MODE.read() {
            return;
        }
        if try_get_mostro_keys().is_none() {
            return;
        }
        let Some(cfg) = MOSTRO_NODE_CONFIG.read().clone() else {
            return;
        };
        let pk = cfg.pubkey.clone();
        let info_ready = crate::stores::mostro::MOSTRO_NODE_INFO.read().is_some()
            || cfg.info_updated_at > 0
            || info_hydrated_for.read().as_deref() == Some(pk.as_str());
        if !info_ready {
            return;
        }
        if rep_fetched_for.peek().as_deref() == Some(pk.as_str()) {
            return;
        }
        rep_fetched_for.set(Some(pk));
        spawn(async move {
            if let Err(e) = crate::stores::mostro::fetch_own_user_info().await {
                log::debug!("Mostro own user-info query skipped/failed: {e}");
            }
        });
    });

    // Clear TRADE_UNREAD when user opens the Mostro hub.
    use_effect(move || {
        if *crate::stores::mostro::TRADE_UNREAD.peek() != 0 {
            *crate::stores::mostro::TRADE_UNREAD.write() = 0;
        }
    });

    // Reload orders + kind-38385 info + kind-38389 health when client initializes or daemon changes.
    {
        let daemon_pk_key = daemon_pubkey_key.clone();
        use_effect(use_reactive!(|daemon_pk_key| {
            let daemon_pk_str = daemon_pk_key;
            let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
            if !client_initialized {
                return;
            }
            let stamp = reload_guard.bump();
            spawn(async move {
                if p2p_store::get_all_cached_orders().is_empty() {
                    loading.set(true);
                }
                error.set(None);
                ensure_node_relays_connected().await;
                if reload_guard.is_stale(stamp) {
                    return;
                }
                let cfg_opt = MOSTRO_NODE_CONFIG.read().clone();
                if let Some(cfg) = cfg_opt
                    && let Ok(node_pk) = parse_node_pubkey(&cfg.pubkey)
                {
                    let _ = crate::stores::mostro::client::fetch_and_apply_daemon_info(
                        node_pk,
                        &cfg.relays,
                    )
                    .await;
                    if reload_guard.is_stale(stamp) {
                        return;
                    }
                    crate::stores::mostro::health_store::fetch_health_for_daemons(
                        &[node_pk],
                        &cfg.relays,
                    )
                    .await;
                    if !reload_guard.is_stale(stamp) && !daemon_pk_str.is_empty() {
                        info_hydrated_for.set(Some(daemon_pk_str));
                    }
                }
                if reload_guard.is_stale(stamp) {
                    return;
                }
                if let Err(e) = crate::stores::mostro::sync_relays_from_nip65().await {
                    log::warn!("NIP-65 relay sync failed: {e}");
                }
                if reload_guard.is_stale(stamp) {
                    return;
                }
                if let Err(e) = p2p_store::fetch_all_orders().await
                    && !reload_guard.is_stale(stamp)
                    && p2p_store::get_all_cached_orders().is_empty()
                {
                    error.set(Some(e));
                }
                if !reload_guard.is_stale(stamp) {
                    loading.set(false);
                }
            });
        }));
    }

    // Periodic BTC/fiat spot refresh
    use_future(move || async move {
        if btc_price::prices_are_stale() {
            let _ = btc_price::fetch_btc_prices().await;
        }
        if yadio::rates_are_stale() {
            let _ = yadio::fetch_yadio_rates().await;
        }
        loop {
            crate::platform::timer::sleep(Duration::from_secs(300)).await;
            if !btc_price::mostro_rates_are_fresh() {
                if btc_price::prices_are_stale() {
                    let _ = btc_price::fetch_btc_prices().await;
                }
                if yadio::rates_are_stale() {
                    let _ = yadio::fetch_yadio_rates().await;
                }
            }
        }
    });

    // 1. Live order book subscription targeted at daemon + P2P specialty relays.
    {
        let live_filter = Some(
            Filter::new()
                .kind(Kind::PeerToPeerOrder)
                .custom_tag(SingleLetterTag::from_char('z').unwrap(), "order")
                .limit(0),
        );
        crate::hooks::use_relay_subscription_to(
            live_filter,
            None,
            orderbook_relays,
            move |event: &nostr::event::Event| {
                p2p_store::upsert_order_from_event(event);
                crate::stores::mostro::reconciliation::reconcile_order_event(event);
            },
        );
    }

    // 2. Daemon info subscription (kind 38385) targeted at daemon relays.
    {
        let info_filter = daemon_pk_opt.map(|pk| {
            Filter::new()
                .kind(Kind::Custom(38385))
                .author(pk)
                .identifier(pk.to_hex())
                .limit(1)
        });
        crate::hooks::use_relay_subscription_to(
            info_filter,
            None,
            daemon_relays.clone(),
            move |event: &nostr::event::Event| {
                crate::stores::mostro::update_pow_from_event(event);
            },
        );
    }

    // 3. Daemon NIP-65 relay list subscription targeted at daemon + indexer relays.
    {
        let nip65_filter = daemon_pk_opt.map(|pk| {
            Filter::new()
                .kind(Kind::Custom(10002))
                .author(pk)
                .limit(0)
        });
        crate::hooks::use_relay_subscription_to(
            nip65_filter,
            None,
            nip65_relays,
            move |event: &nostr::event::Event| {
                let event = event.clone();
                spawn(async move {
                    if let Err(e) =
                        crate::stores::mostro::node_config::update_relays_from_nip65_event(&event)
                    {
                        log::warn!("NIP-65 relay update failed: {e}");
                        return;
                    }
                    if let Some(client) = crate::stores::nostr_client::get_client() {
                        crate::stores::relay::specialty::ensure_p2p_relays_connected(&client).await;
                    }
                });
            },
        );
    }

    // 4. Daemon exchange-rates subscription (kind 30078, d = "mostro-rates").
    {
        let rates_filter = daemon_pk_opt.map(|pk| {
            Filter::new()
                .kind(Kind::Custom(30078))
                .author(pk)
                .identifier("mostro-rates")
                .limit(1)
        });
        crate::hooks::use_relay_subscription_to(
            rates_filter,
            None,
            daemon_relays.clone(),
            move |event: &nostr::event::Event| {
                let expected_pk_opt = MOSTRO_NODE_CONFIG
                    .read()
                    .as_ref()
                    .and_then(|n| parse_node_pubkey(&n.pubkey).ok());
                if let Some(expected_pk) = expected_pk_opt
                    && let Err(e) = btc_price::ingest_mostro_rates_event(event, &expected_pk)
                {
                    log::debug!("Mostro rates ingest skipped: {e}");
                }
            },
        );
    }

    // 5. Daemon health telemetry subscription (kind 38389).
    {
        let health_filter =
            daemon_pk_opt.map(crate::stores::mostro::health_store::health_filter_for_daemon);
        crate::hooks::use_relay_subscription_to(
            health_filter,
            None,
            daemon_relays.clone(),
            move |event: &nostr::event::Event| {
                crate::stores::mostro::health_store::ingest_health_event(event);
            },
        );
    }

    // Single-source-of-truth filtered order book memo returning `Rc<Vec<P2POrder>>`.
    let filtered_orders: Memo<Rc<Vec<P2POrder>>> = use_memo(move || {
        let active_daemon_hex = MOSTRO_NODE_CONFIG
            .read()
            .as_ref()
            .and_then(|n| parse_node_pubkey(&n.pubkey).ok())
            .map(|pk| pk.to_hex());

        let all_orders = p2p_store::get_all_cached_orders();
        let current_tab = *tab.read();
        let current_filters = filters.read().clone();
        let current_sort = *sort_by.read();
        let only_mostro = *mostro_only.read();
        let apply_wot = !only_mostro && *wot_only.read();
        let _wot_v = if apply_wot {
            *wot_store::WOT_VERSION.read()
        } else {
            0
        };

        let mut result: Vec<P2POrder> = all_orders
            .into_iter()
            .filter(|o| match current_tab {
                OrderTab::All => true,
                // Taker-oriented: Buy BTC takes seller orders; Sell BTC takes buyer orders.
                OrderTab::BuyBtc => o.order_type == OrderType::Sell,
                OrderTab::SellBtc => o.order_type == OrderType::Buy,
            })
            .collect();

        if only_mostro {
            if let Some(ref pk_hex) = active_daemon_hex {
                result.retain(|o| o.pubkey == *pk_hex);
            } else {
                result.retain(|o| o.platform.as_deref() == Some("mostro"));
            }
        } else if apply_wot && wot_store::is_wot_active() {
            let min_score = wot_store::configured_min_score();
            result.retain(|o| {
                wot_store::get_trust_snapshot(&o.pubkey)
                    .verdict(min_score)
                    .is_known()
                    .unwrap_or(true)
            });
        }

        if !current_filters.is_empty() {
            result = p2p_store::filter_orders(&result, &current_filters);
        }
        // Hide expired orders
        result.retain(|o| o.expires_at.is_none() || o.time_remaining().is_some());
        p2p_store::sort_orders(&mut result, current_sort);
        Rc::new(result)
    });

    // Quick-currency pills + conditional auto-promotion of `XSL / BTC` pill
    let xsl_active = filters
        .read()
        .currency
        .as_deref()
        .is_some_and(nostrblue_mostro::scruple::is_scruple_currency);
    let daemon_accepts_xsl = node_cfg.as_ref().is_some_and(|c| {
        c.fiat_currencies_accepted
            .iter()
            .any(|cur| nostrblue_mostro::scruple::is_scruple_currency(cur))
    });
    let scruple_configured = {
        let s = crate::stores::ui::p2p_settings::MOSTRO_SETTINGS.read();
        s.scruple_default_address
            .as_deref()
            .is_some_and(|a| !a.trim().is_empty())
            || s.scruple_electrum_url
                .as_deref()
                .is_some_and(|u| !u.trim().is_empty())
    };
    let has_xsl_orders = p2p_store::get_all_cached_orders()
        .iter()
        .any(|o| nostrblue_mostro::scruple::is_scruple_currency(&o.currency) && !o.is_expired());
    let show_xsl_pill = daemon_accepts_xsl || scruple_configured || xsl_active || has_xsl_orders;

    let quick_currencies: Vec<String> = {
        let mut list = Vec::new();
        let pref = crate::stores::ui::p2p_settings::default_fiat_or_usd();
        if !nostrblue_mostro::scruple::is_scruple_currency(&pref) {
            list.push(pref);
        }
        if let Some(ref cfg) = node_cfg {
            for cur in &cfg.fiat_currencies_accepted {
                let up = cur.to_uppercase();
                if !nostrblue_mostro::scruple::is_scruple_currency(&up)
                    && !list.iter().any(|c| c == &up)
                    && list.len() < 4
                {
                    list.push(up);
                }
            }
        }
        for fallback in ["USD", "EUR", "BRL"] {
            if list.len() >= 4 {
                break;
            }
            if !list.iter().any(|c| c == fallback) {
                list.push(fallback.to_string());
            }
        }
        list
    };

    let in_maintenance = node_cfg.as_ref().is_some_and(|n| n.maintenance_mode);
    let orders_rc = filtered_orders.read().clone();
    let order_count = orders_rc.len();
    let show_network_meta = !*mostro_only.read();
    let active_filter_chips = collect_active_filter_chips(&filters.read());

    rsx! {
        div { class: "min-h-screen bg-background pb-24",
            MostroHeader {
                active_tab: MostroHubTab::OrderBook,
                on_open_discovery: move |_| show_discover_modal.set(true),
            }

            if *show_discover_modal.read() {
                DaemonDiscoveryModal {
                    on_close: move |_| show_discover_modal.set(false),
                    on_daemon_selected: move |_| show_discover_modal.set(false),
                }
            }

            // Slide-Over Filters Sheet
            if *show_filters.read() {
                Sheet {
                    open: true,
                    on_open_change: move |next: bool| {
                        if !next {
                            show_filters.set(false);
                        }
                    },
                    SheetContent {
                        side: SheetSide::Right,
                        class: "bg-card h-full p-0 border-l border-border flex flex-col overflow-hidden".to_string(),
                        style: "width: min(24rem, 100vw); gap: 0;",
                        aria_label: "Order Book Filters",
                        div { class: "px-4 py-3.5 border-b border-border flex items-center justify-between gap-2 shrink-0",
                            div { class: "flex items-center gap-2",
                                FilterIcon { class: "w-4 h-4 text-primary".to_string() }
                                h2 { class: "text-sm font-bold text-foreground", "Order Filters" }
                            }
                            button {
                                r#type: "button",
                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                aria_label: "Close filters",
                                onclick: move |_| show_filters.set(false),
                                CloseIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        div { class: "flex-1 overflow-y-auto scrollbar-minimal",
                            P2POrderFilters {
                                filters,
                                on_apply: move |_| show_filters.set(false),
                                on_clear: move |_| show_filters.set(false),
                            }
                        }
                    }
                }
            }

            // Actionable Daemon Status / Safety Alerts Stack
            div { class: "max-w-6xl mx-auto px-3 sm:px-4 pt-3 space-y-2.5",
                if let Some(health) = crate::stores::mostro::health_store::get_health(&daemon_pubkey_key) {
                    {
                        let now_s = crate::platform::timestamp::now_secs() as i64;
                        let expired = health.is_expired(now_s);
                        let unhealthy = health.unhealthy_checks();
                        if health.status != nostrblue_mostro::health::HealthStatus::Ok || expired {
                            let detail = if expired {
                                "Daemon health heartbeat has expired — relays or daemon may be offline.".to_string()
                            } else if !unhealthy.is_empty() {
                                let names: Vec<String> = unhealthy
                                    .iter()
                                    .map(|c| format!("{} ({})", c.display_name(), c.state.label()))
                                    .collect();
                                format!(
                                    "Daemon reports {} status — affected subsystems: {}.",
                                    health.status.label().to_lowercase(),
                                    names.join(", ")
                                )
                            } else {
                                format!("Daemon reports {} health status.", health.status.label().to_lowercase())
                            };
                            let cls = if health.status == nostrblue_mostro::health::HealthStatus::Down {
                                "px-3.5 py-2.5 rounded-2xl border border-destructive/40 bg-destructive/10 text-destructive text-xs flex items-center justify-between gap-3"
                            } else {
                                "px-3.5 py-2.5 rounded-2xl border border-amber-500/40 bg-amber-500/10 text-amber-800 dark:text-amber-300 text-xs flex items-center justify-between gap-3"
                            };
                            rsx! {
                                div { class: "{cls}",
                                    div { class: "flex items-center gap-2 min-w-0",
                                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                        span { "{detail}" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "underline font-semibold shrink-0 cursor-pointer",
                                        onclick: move |_| show_discover_modal.set(true),
                                        "Switch node"
                                    }
                                }
                            }
                        } else {
                            rsx! {}
                        }
                    }
                }

                if let Some(retry_state) = crate::stores::mostro::pending_retry::current_for_daemon(&daemon_pubkey_key) {
                    div { class: "px-3.5 py-2.5 rounded-2xl border border-primary/40 bg-primary/10 text-foreground text-xs flex items-center justify-between gap-2 flex-wrap",
                        span {
                            if retry_state.synced {
                                "Trade index synced — ready to retry: {retry_state.intent.summary()}"
                            } else {
                                "Syncing trade index with daemon for: {retry_state.intent.summary()}…"
                            }
                        }
                        div { class: "flex items-center gap-2 shrink-0",
                            if retry_state.synced {
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1 rounded-xl bg-primary hover:bg-primary/90 text-primary-foreground font-semibold disabled:opacity-50 cursor-pointer",
                                    disabled: *retrying_index_order.read(),
                                    onclick: move |_| {
                                        retrying_index_order.set(true);
                                        spawn(async move {
                                            match crate::stores::mostro::pending_retry::execute_retry().await {
                                                Ok(order_id) => {
                                                    let _ = navigator().push(Route::MostroTradeDetail { order_id });
                                                }
                                                Err(e) => {
                                                    crate::stores::mostro::enqueue_background_toast(
                                                        "Retry failed".to_string(),
                                                        e,
                                                    );
                                                }
                                            }
                                            retrying_index_order.set(false);
                                        });
                                    },
                                    if *retrying_index_order.read() { "Retrying…" } else { "Retry Now" }
                                }
                            }
                            button {
                                r#type: "button",
                                class: "text-muted-foreground hover:text-foreground cursor-pointer",
                                onclick: move |_| crate::stores::mostro::pending_retry::clear(),
                                "Dismiss"
                            }
                        }
                    }
                }

                if in_maintenance {
                    div { class: "px-3.5 py-2.5 rounded-2xl border border-amber-500/40 bg-amber-500/10 text-amber-800 dark:text-amber-300 text-xs flex items-center justify-between gap-3",
                        div { class: "flex items-center gap-2",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "Daemon is in maintenance mode — creating or taking orders is temporarily paused. Active trades can still finish." }
                        }
                        button {
                            r#type: "button",
                            class: "underline font-semibold shrink-0 cursor-pointer",
                            onclick: move |_| show_discover_modal.set(true),
                            "Switch node"
                        }
                    }
                }

                if node_cfg.as_ref().is_some_and(|n| n.is_legacy_v1()) {
                    div { class: "px-3.5 py-2.5 rounded-2xl border border-destructive/40 bg-destructive/10 text-destructive text-xs flex items-center justify-between gap-3",
                        div { class: "flex items-center gap-2",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "This daemon advertises legacy protocol v1, which is incompatible with protocol v2 clients." }
                        }
                        button {
                            r#type: "button",
                            class: "underline font-semibold shrink-0 cursor-pointer",
                            onclick: move |_| show_discover_modal.set(true),
                            "Switch node"
                        }
                    }
                }

                if let Some(ref cfg) = node_cfg {
                    if cfg.is_cashu_escrow() {
                        {
                            let mints = cfg.all_cashu_mint_urls();
                            let mint_desc = if mints.is_empty() {
                                "any Cashu mint".to_string()
                            } else {
                                mints.join(", ")
                            };
                            let lock_note = cfg
                                .cashu_escrow_locktime_days
                                .map(|d| format!(" · {d}d locktime"))
                                .unwrap_or_default();
                            rsx! {
                                div { class: "px-3.5 py-2 rounded-2xl border border-purple-500/30 bg-purple-500/10 text-purple-700 dark:text-purple-300 text-xs flex items-center gap-2",
                                    WalletIcon { class: "w-4 h-4 shrink-0".to_string() }
                                    span { "Cashu 2-of-3 Escrow Daemon ({mint_desc}{lock_note})" }
                                }
                            }
                        }
                    }
                }

                // Order Book Control Bar (Taker Side Tabs + Currency Pills + Scope + Tools)
                div { class: "rounded-2xl border border-border bg-card p-3 space-y-2.5",
                    // Row A: Taker-oriented Side Tabs + Scope Switcher + WoT Pill
                    div { class: "flex items-center justify-between gap-2.5 flex-wrap",
                        div { class: "inline-flex items-center p-1 rounded-xl bg-muted/70 border border-border/60 gap-0.5",
                            SideTabButton {
                                label: "All",
                                active: *tab.read() == OrderTab::All,
                                active_cls: "bg-background text-foreground shadow-xs",
                                onclick: move |_| tab.set(OrderTab::All),
                            }
                            SideTabButton {
                                label: "Buy BTC",
                                active: *tab.read() == OrderTab::BuyBtc,
                                active_cls: "bg-emerald-600 text-white shadow-xs",
                                onclick: move |_| tab.set(OrderTab::BuyBtc),
                            }
                            SideTabButton {
                                label: "Sell BTC",
                                active: *tab.read() == OrderTab::SellBtc,
                                active_cls: "bg-amber-600 text-white shadow-xs",
                                onclick: move |_| tab.set(OrderTab::SellBtc),
                            }
                        }

                        div { class: "flex items-center gap-1.5 flex-wrap",
                            // Scope segmented toggle
                            div { class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60 text-xs",
                                button {
                                    r#type: "button",
                                    class: if *mostro_only.read() {
                                        "px-2.5 py-1 rounded-full font-semibold bg-background text-foreground shadow-xs transition cursor-pointer"
                                    } else {
                                        "px-2.5 py-1 rounded-full font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        user_toggled_scope.set(true);
                                        mostro_only.set(true);
                                    },
                                    if has_daemon_config { "This Daemon" } else { "Mostro" }
                                }
                                button {
                                    r#type: "button",
                                    class: if !*mostro_only.read() {
                                        "px-2.5 py-1 rounded-full font-semibold bg-background text-foreground shadow-xs transition cursor-pointer"
                                    } else {
                                        "px-2.5 py-1 rounded-full font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        user_toggled_scope.set(true);
                                        mostro_only.set(false);
                                    },
                                    "All Networks"
                                }
                            }

                            if !*mostro_only.read() {
                                WotTogglePill {
                                    active: *wot_only.read(),
                                    compact: true,
                                    on_toggle: move |_| wot_only.toggle(),
                                }
                            }

                            span { class: "text-xs font-mono text-muted-foreground tabular-nums px-1.5",
                                "{order_count} open"
                            }
                        }
                    }

                    // Row B: Quick Currency Pills (+ auto-promoted XSL/BTC) + Filters + Depth + View + Sort
                    div { class: "flex items-center justify-between gap-2 flex-wrap pt-2 border-t border-border/60",
                        div { class: "flex items-center gap-1.5 flex-wrap",
                            for cur in quick_currencies.iter() {
                                {
                                    let is_sel = filters
                                        .read()
                                        .currency
                                        .as_deref()
                                        .is_some_and(|c| c.eq_ignore_ascii_case(cur));
                                    let cur_click = cur.clone();
                                    rsx! {
                                        button {
                                            key: "cur-{cur}",
                                            r#type: "button",
                                            class: if is_sel {
                                                "px-2.5 py-1 rounded-full text-xs font-semibold bg-primary text-primary-foreground transition cursor-pointer"
                                            } else {
                                                "px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                let cur_state = filters.read().currency.clone();
                                                if cur_state.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(&cur_click)) {
                                                    filters.write().currency = None;
                                                } else {
                                                    filters.write().currency = Some(cur_click.clone());
                                                }
                                            },
                                            "{cur}"
                                        }
                                    }
                                }
                            }

                            if show_xsl_pill {
                                button {
                                    r#type: "button",
                                    class: if xsl_active {
                                        "px-2.5 py-1 rounded-full text-xs font-semibold bg-teal-600 text-white transition cursor-pointer"
                                    } else {
                                        "px-2.5 py-1 rounded-full text-xs font-semibold border border-teal-500/40 text-teal-700 dark:text-teal-300 hover:bg-teal-500/10 transition cursor-pointer"
                                    },
                                    title: "Filter order book to Scruple (XSL) ↔ BTC market",
                                    onclick: move |_| {
                                        if xsl_active {
                                            filters.write().currency = None;
                                        } else {
                                            filters.write().currency = Some("XSL".to_string());
                                            if !*scruple_health_fetched.peek() {
                                                scruple_health_fetched.set(true);
                                                let url = crate::stores::ui::p2p_settings::effective_scruple_electrum_url();
                                                spawn(async move {
                                                    if let Ok(h) = nostrblue_services_api::scruple_electrum::get_health(&url).await {
                                                        scruple_health.set(Some(h));
                                                    }
                                                });
                                            }
                                        }
                                    },
                                    "XSL / BTC"
                                }
                            }

                            button {
                                r#type: "button",
                                class: if !active_filter_chips.is_empty() {
                                    "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-semibold bg-primary/12 text-primary border border-primary/35 hover:bg-primary/20 transition cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium border border-border text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                },
                                onclick: move |_| show_filters.set(true),
                                FilterIcon { class: "w-3.5 h-3.5".to_string() }
                                span { "Filters" }
                                if !active_filter_chips.is_empty() {
                                    span { class: "px-1.5 py-0.2 rounded-full bg-primary text-primary-foreground text-[10px] font-bold tabular-nums",
                                        "{active_filter_chips.len()}"
                                    }
                                }
                            }

                            button {
                                r#type: "button",
                                class: if *show_depth_chart.read() {
                                    "px-2.5 py-1 rounded-full text-xs font-semibold bg-accent text-foreground border border-border transition cursor-pointer"
                                } else {
                                    "px-2.5 py-1 rounded-full text-xs font-medium border border-border text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| show_depth_chart.toggle(),
                                "Depth"
                            }
                        }

                        div { class: "flex items-center gap-2",
                            // Desktop Table / Cards switch
                            div { class: "hidden md:inline-flex rounded-xl border border-border overflow-hidden text-xs",
                                button {
                                    r#type: "button",
                                    class: if *view_mode.read() == OrderBookView::Table {
                                        "px-2.5 py-1 bg-accent text-foreground font-semibold cursor-pointer"
                                    } else {
                                        "px-2.5 py-1 text-muted-foreground hover:text-foreground cursor-pointer"
                                    },
                                    onclick: move |_| view_mode.set(OrderBookView::Table),
                                    "Table"
                                }
                                button {
                                    r#type: "button",
                                    class: if *view_mode.read() == OrderBookView::Cards {
                                        "px-2.5 py-1 bg-accent text-foreground font-semibold border-l border-border cursor-pointer"
                                    } else {
                                        "px-2.5 py-1 text-muted-foreground hover:text-foreground border-l border-border cursor-pointer"
                                    },
                                    onclick: move |_| view_mode.set(OrderBookView::Cards),
                                    "Cards"
                                }
                            }
                            select {
                                class: "text-xs bg-background border border-border rounded-xl px-2.5 py-1.5 text-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                aria_label: "Sort orders",
                                value: "{sort_by.read():?}",
                                onchange: move |evt| {
                                    let value = evt.value();
                                    let new_sort = match value.as_str() {
                                        "Newest" => OrderSortBy::Newest,
                                        "Oldest" => OrderSortBy::Oldest,
                                        "PremiumLow" => OrderSortBy::PremiumLow,
                                        "PremiumHigh" => OrderSortBy::PremiumHigh,
                                        "AmountLow" => OrderSortBy::AmountLow,
                                        "AmountHigh" => OrderSortBy::AmountHigh,
                                        "RatingHigh" => OrderSortBy::RatingHigh,
                                        "RatingLow" => OrderSortBy::RatingLow,
                                        _ => OrderSortBy::Newest,
                                    };
                                    sort_by.set(new_sort);
                                },
                                option { value: "Newest", "Newest" }
                                option { value: "Oldest", "Oldest" }
                                option { value: "PremiumLow", "Lowest Premium" }
                                option { value: "PremiumHigh", "Highest Premium" }
                                option { value: "AmountLow", "Smallest Amount" }
                                option { value: "AmountHigh", "Largest Amount" }
                                option { value: "RatingHigh", "Highest Rating" }
                                option { value: "RatingLow", "Lowest Rating" }
                            }
                        }
                    }

                    // Active Removable Filter Chips
                    if !active_filter_chips.is_empty() {
                        div { class: "flex items-center gap-1.5 flex-wrap pt-2 border-t border-border/40",
                            for (chip_key, chip_label) in active_filter_chips.iter() {
                                {
                                    let key_rm = *chip_key;
                                    rsx! {
                                        button {
                                            key: "{chip_label}",
                                            r#type: "button",
                                            class: "inline-flex items-center gap-1 px-2.5 py-0.5 rounded-full text-[11px] font-medium bg-primary/10 text-primary border border-primary/25 hover:bg-primary/20 transition cursor-pointer",
                                            onclick: move |_| clear_single_filter(&mut filters.write(), key_rm),
                                            span { "{chip_label}" }
                                            XIcon { class: "w-3 h-3".to_string() }
                                        }
                                    }
                                }
                            }
                            button {
                                r#type: "button",
                                class: "text-[11px] font-medium text-muted-foreground hover:text-foreground px-1.5 cursor-pointer",
                                onclick: move |_| filters.write().clear(),
                                "Clear all"
                            }
                        }
                    }
                }

                // Dedicated XSL/BTC Market Strip (when XSL currency filter is active)
                if xsl_active {
                    {
                        let best_ask_sats_per_xsl: Option<f64> = orders_rc
                            .iter()
                            .filter(|o| o.order_type == OrderType::Sell && o.amount_sats > 0)
                            .filter_map(|o| match o.fiat_amount {
                                crate::utils::nip69::FiatAmount::Fixed(v) if v >= 1.0 => {
                                    nostrblue_mostro::scruple::sats_per_xsl(o.amount_sats, v.round() as u64)
                                }
                                _ => None,
                            })
                            .fold(None, |acc, r| Some(acc.map_or(r, |a| a.min(r))));
                        let best_bid_sats_per_xsl: Option<f64> = orders_rc
                            .iter()
                            .filter(|o| o.order_type == OrderType::Buy && o.amount_sats > 0)
                            .filter_map(|o| match o.fiat_amount {
                                crate::utils::nip69::FiatAmount::Fixed(v) if v >= 1.0 => {
                                    nostrblue_mostro::scruple::sats_per_xsl(o.amount_sats, v.round() as u64)
                                }
                                _ => None,
                            })
                            .fold(None, |acc, r| Some(acc.map_or(r, |a| a.max(r))));
                        let ref_rate = best_ask_sats_per_xsl.or(best_bid_sats_per_xsl);
                        let implied_usd = ref_rate.and_then(|spx| {
                            let btc_usd = btc_price::get_btc_price("USD")?;
                            Some((spx / 100_000_000.0) * btc_usd)
                        });
                        let health_snap = scruple_health.read().clone();
                        rsx! {
                            div { class: "p-3.5 rounded-2xl bg-teal-500/10 border border-teal-500/30 flex items-center justify-between gap-3 flex-wrap text-xs",
                                div { class: "flex items-center gap-3 flex-wrap tabular-nums",
                                    span { class: "font-semibold text-teal-700 dark:text-teal-300",
                                        "Scruple (XSL) / BTC Market"
                                    }
                                    if let Some(bid) = best_bid_sats_per_xsl {
                                        span { class: "text-foreground",
                                            "Best Bid: "
                                            strong { "{bid.round() as u64} sats/XSL" }
                                        }
                                    }
                                    if let Some(ask) = best_ask_sats_per_xsl {
                                        span { class: "text-foreground",
                                            "Best Ask: "
                                            strong { "{ask.round() as u64} sats/XSL" }
                                        }
                                    }
                                    if let Some(usd) = implied_usd {
                                        span { class: "text-muted-foreground", "~${usd:.4} / XSL" }
                                    }
                                    if let Some(ref h) = health_snap {
                                        span { class: "px-2 py-0.5 rounded-full bg-background/80 border border-border font-mono text-[11px]",
                                            "Scruple {h.network} #{h.height}"
                                            if h.synced { " (synced)" } else { " (syncing)" }
                                        }
                                    }
                                }
                                Link {
                                    to: Route::MostroCreateOrder {},
                                    class: "px-3 py-1.5 rounded-xl bg-teal-600 hover:bg-teal-700 text-white font-semibold shrink-0 transition",
                                    "Create XSL Order"
                                }
                            }
                        }
                    }
                }

                // Optional Market Depth Chart
                if *show_depth_chart.read() {
                    div { class: "space-y-2",
                        if *loading.read() && orders_rc.is_empty() {
                            P2PDepthChartSkeleton {}
                        } else {
                            P2PDepthChart { orders: (*orders_rc).clone() }
                        }
                    }
                }

                // Main Order Book Surface
                if !*nostr_client::CLIENT_INITIALIZED.read() {
                    ClientInitializing {}
                } else if auth_store::is_authenticated()
                    && *mostro_terms::P2P_TERMS_ACCEPTED.read() == Some(false)
                {
                    TermsAcceptanceModal { terms: Terms::MostroTrading, on_accept: move |_| {} }
                } else if *loading.read() && orders_rc.is_empty() {
                    div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                        for i in 0..6 {
                            P2POrderCardSkeleton { key: "skel-{i}" }
                        }
                    }
                } else if let Some(err) = error.read().as_ref() {
                    div { class: "rounded-2xl border border-border bg-card p-8 text-center space-y-3",
                        p { class: "text-sm text-destructive", "Failed to load orders: {err}" }
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-4 py-2 bg-primary text-primary-foreground rounded-xl text-sm font-semibold cursor-pointer",
                            onclick: move |_| {
                                let stamp = reload_guard.bump();
                                spawn(async move {
                                    loading.set(true);
                                    error.set(None);
                                    if let Err(e) = p2p_store::fetch_all_orders().await
                                        && !reload_guard.is_stale(stamp)
                                    {
                                        error.set(Some(e));
                                    }
                                    if !reload_guard.is_stale(stamp) {
                                        loading.set(false);
                                    }
                                });
                            },
                            RefreshIcon { class: "w-4 h-4".to_string() }
                            "Retry"
                        }
                    }
                } else if orders_rc.is_empty() {
                    div { class: "nb-orb-surface rounded-2xl border border-border p-10 text-center space-y-3",
                        ArrowsExchangeIcon { class: "w-10 h-10 text-primary mx-auto".to_string() }
                        h3 { class: "text-base font-bold text-foreground", "No matching orders right now" }
                        p { class: "text-xs sm:text-sm text-muted-foreground max-w-md mx-auto leading-relaxed",
                            "Adjust your filters, switch daemons, explore All Networks, or publish a new order."
                        }
                        div { class: "flex items-center justify-center gap-2 flex-wrap pt-1",
                            if !active_filter_chips.is_empty() || *tab.read() != OrderTab::All {
                                button {
                                    r#type: "button",
                                    class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold transition cursor-pointer",
                                    onclick: move |_| {
                                        tab.set(OrderTab::All);
                                        filters.write().clear();
                                    },
                                    "Reset Filters"
                                }
                            }
                            if !in_maintenance {
                                Link {
                                    to: Route::MostroCreateOrder {},
                                    class: "px-3.5 py-2 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition",
                                    "Create Order"
                                }
                            }
                        }
                    }
                } else {
                    if *view_mode.read() == OrderBookView::Table {
                        // Desktop order-book table
                        div { class: "hidden md:block rounded-2xl border border-border bg-card overflow-hidden",
                            div { class: "overflow-x-auto",
                                table { class: "w-full text-left border-collapse",
                                    thead { class: "border-b border-border bg-muted/40 text-[11px] uppercase tracking-wider text-muted-foreground",
                                        tr {
                                            th { class: "py-3 pl-4 pr-3 font-semibold", "Order" }
                                            th { class: "py-3 px-3 font-semibold", "Amount" }
                                            th { class: "py-3 px-3 font-semibold", "BTC / Premium" }
                                            th { class: "py-3 px-3 font-semibold", "Payment" }
                                            th { class: "py-3 px-3 font-semibold", "Reputation" }
                                            th { class: "py-3 pl-3 pr-4 font-semibold text-right", "Action" }
                                        }
                                    }
                                    tbody { class: "divide-y divide-border/70 text-sm",
                                        for order in orders_rc.iter() {
                                            OrderBookRow {
                                                key: "{order.naddr}",
                                                order: order.clone(),
                                                show_network_meta,
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        // Mobile stacked cards below md
                        div { class: "md:hidden space-y-3",
                            for order in orders_rc.iter() {
                                P2POrderCard {
                                    key: "{order.naddr}",
                                    order: order.clone(),
                                    show_network_meta,
                                }
                            }
                        }
                    } else {
                        div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                            for order in orders_rc.iter() {
                                P2POrderCard {
                                    key: "{order.naddr}",
                                    order: order.clone(),
                                    show_network_meta,
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
enum FilterChipKey {
    Currency,
    Status,
    AmountRange,
    MinRating,
    Network,
    Layer,
    PaymentMethod,
    Platform,
}

fn collect_active_filter_chips(f: &P2PFilterState) -> Vec<(FilterChipKey, String)> {
    let mut chips = Vec::new();
    if let Some(ref cur) = f.currency {
        chips.push((FilterChipKey::Currency, format!("Currency: {cur}")));
    }
    if let Some(st) = f.status {
        chips.push((FilterChipKey::Status, format!("Status: {}", st.as_str())));
    }
    if f.min_amount.is_some() || f.max_amount.is_some() {
        let min_s = f.min_amount.map(|v| format!("{v:.0}")).unwrap_or_else(|| "0".to_string());
        let max_s = f.max_amount.map(|v| format!("{v:.0}")).unwrap_or_else(|| "∞".to_string());
        chips.push((FilterChipKey::AmountRange, format!("Amount: {min_s}–{max_s}")));
    }
    if let Some(r) = f.min_rating {
        chips.push((FilterChipKey::MinRating, format!("Rating: {r:.1}+")));
    }
    if let Some(net) = f.network {
        chips.push((FilterChipKey::Network, format!("Network: {}", net.as_str())));
    }
    if let Some(layer) = f.layer {
        chips.push((FilterChipKey::Layer, format!("Layer: {}", layer.as_str())));
    }
    if let Some(ref pm) = f.payment_method {
        chips.push((FilterChipKey::PaymentMethod, format!("Pay: {pm}")));
    }
    if let Some(ref plat) = f.platform {
        chips.push((FilterChipKey::Platform, format!("Platform: {plat}")));
    }
    chips
}

fn clear_single_filter(f: &mut P2PFilterState, key: FilterChipKey) {
    match key {
        FilterChipKey::Currency => f.currency = None,
        FilterChipKey::Status => f.status = None,
        FilterChipKey::AmountRange => {
            f.min_amount = None;
            f.max_amount = None;
        }
        FilterChipKey::MinRating => f.min_rating = None,
        FilterChipKey::Network => f.network = None,
        FilterChipKey::Layer => f.layer = None,
        FilterChipKey::PaymentMethod => f.payment_method = None,
        FilterChipKey::Platform => f.platform = None,
    }
}

#[component]
fn SideTabButton(
    label: &'static str,
    active: bool,
    active_cls: &'static str,
    onclick: EventHandler<MouseEvent>,
) -> Element {
    let cls = if active {
        format!("px-3 py-1.5 rounded-lg text-xs font-semibold transition cursor-pointer {active_cls}")
    } else {
        "px-3 py-1.5 rounded-lg text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer".to_string()
    };
    rsx! {
        button {
            r#type: "button",
            class: "{cls}",
            onclick: move |e| onclick.call(e),
            "{label}"
        }
    }
}

#[component]
fn OrderBookRow(order: P2POrder, show_network_meta: bool) -> Element {
    let mut report_open = use_signal(|| false);
    let is_xsl = nostrblue_mostro::scruple::is_scruple_currency(&order.currency);
    let amount_display = if is_xsl {
        format!(
            "{} {}",
            nostrblue_mostro::scruple::SCRUPLE_SYMBOL,
            order.fiat_amount.display(&order.currency)
        )
    } else {
        order.fiat_amount.display(&order.currency)
    };
    let implied_sats_per_xsl: Option<u64> = if is_xsl && order.amount_sats > 0 {
        match order.fiat_amount {
            crate::utils::nip69::FiatAmount::Fixed(v) if v >= 1.0 => {
                nostrblue_mostro::scruple::sats_per_xsl(order.amount_sats, v.round() as u64)
                    .map(|r| r.round() as u64)
            }
            _ => None,
        }
    } else {
        None
    };
    let sats_display = if order.amount_sats > 0 {
        format_sats_with_unit(order.amount_sats)
    } else if let Some(price) = btc_price::get_btc_price(&order.currency) {
        let sats = order.calc_sats_at_rate(price);
        format!("~{}", format_sats_with_unit(sats))
    } else {
        "Market".to_string()
    };
    let (prem_text, prem_cls) = if let Some(spx) = implied_sats_per_xsl {
        (format!("{spx} sats/XSL"), "text-teal-700 dark:text-teal-300")
    } else {
        match order.premium {
            Some(p) if p > 0.0 => (format!("+{p:.1}%"), "text-emerald-600 dark:text-emerald-400"),
            Some(p) if p < 0.0 => (format!("{p:.1}%"), "text-destructive"),
            Some(_) => ("0.0%".to_string(), "text-muted-foreground"),
            None => ("Fixed".to_string(), "text-muted-foreground"),
        }
    };
    let is_mine = !crate::stores::mostro::creation_ledger::entries_for_order(&order.order_id)
        .is_empty();
    let valid_geohash = order
        .geohash
        .as_deref()
        .filter(|g| nostrblue_protocol::places::Bounds::decode(g).is_some())
        .map(str::to_string);

    rsx! {
        tr { class: "hover:bg-accent/35 transition-colors",
            td { class: "py-3 pl-4 pr-3 whitespace-nowrap",
                div { class: "flex items-center gap-1.5",
                    Link {
                        to: Route::MostroOrderDetail { naddr: order.naddr.clone() },
                        class: "inline-flex items-center gap-1.5",
                        P2PTypeBadge { order_type: order.order_type }
                    }
                    if is_mine {
                        span { class: "inline-flex items-center gap-0.5 px-1.5 py-0.5 text-[10px] font-semibold bg-primary/15 text-primary rounded-full",
                            CheckCircleIcon { class: "w-3 h-3".to_string() }
                            "Yours"
                        }
                    }
                    if show_network_meta {
                        WotAuthorCue { author_pubkey: order.pubkey.clone() }
                        if let Some(ref inst) = order.instance_name {
                            span { class: "px-1.5 py-0.5 text-[10px] bg-muted text-muted-foreground rounded-full max-w-[90px] truncate",
                                "{inst}"
                            }
                        } else if let Some(ref plat) = order.platform {
                            span { class: "px-1.5 py-0.5 text-[10px] bg-muted text-muted-foreground rounded-full",
                                "{plat}"
                            }
                        }
                    }
                }
            }
            td { class: "py-3 px-3 whitespace-nowrap font-semibold tabular-nums",
                Link {
                    to: Route::MostroOrderDetail { naddr: order.naddr.clone() },
                    class: "hover:text-primary transition",
                    "{amount_display}"
                }
            }
            td { class: "py-3 px-3 whitespace-nowrap tabular-nums",
                div { class: "inline-flex items-center gap-1 text-xs font-medium text-foreground",
                    BitcoinIcon { class: "w-3.5 h-3.5 text-amber-500 shrink-0".to_string() }
                    "{sats_display}"
                }
                div { class: "text-[11px] font-medium {prem_cls}", "{prem_text}" }
            }
            td { class: "py-3 px-3 max-w-[230px]",
                div { class: "flex flex-wrap items-center gap-1",
                    for method in order.payment_methods.iter().take(2) {
                        span {
                            key: "{method}",
                            class: "px-2 py-0.5 text-[11px] bg-muted text-foreground/90 rounded-lg truncate max-w-[140px]",
                            "{method}"
                        }
                    }
                    if order.payment_methods.len() > 2 {
                        span { class: "px-1 py-0.5 text-[11px] text-muted-foreground",
                            {format!("+{}", order.payment_methods.len() - 2)}
                        }
                    }
                    if let Some(g) = valid_geohash {
                        Link {
                            to: Route::Maps {
                                query: MapQuery::geohash(&g).with_label("F2F Trade Area"),
                            },
                            class: "inline-flex items-center gap-0.5 px-1.5 py-0.5 text-[11px] bg-muted hover:bg-accent rounded-lg font-mono text-foreground transition",
                            MapPinIcon { class: "w-3 h-3 text-primary shrink-0".to_string() }
                            "{g}"
                        }
                    }
                }
            }
            td { class: "py-3 px-3 whitespace-nowrap tabular-nums text-xs",
                if let Some(ref rating) = order.rating {
                    if rating.total_reviews > 0 {
                        div { class: "inline-flex items-center gap-1 font-medium text-foreground",
                            StarFilledIcon { class: "w-3.5 h-3.5 text-amber-500 shrink-0".to_string() }
                            "{rating.average():.1}"
                            span { class: "text-muted-foreground font-normal", "({rating.total_reviews})" }
                        }
                    } else {
                        span { class: "text-muted-foreground", "New" }
                    }
                } else {
                    span { class: "text-muted-foreground", "—" }
                }
            }
            td { class: "py-3 pl-3 pr-4 whitespace-nowrap text-right",
                div { class: "inline-flex items-center justify-end gap-1.5",
                    if show_network_meta && auth_store::is_authenticated() && !is_mine {
                        button {
                            r#type: "button",
                            class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                            title: "Report order (NIP-56)",
                            aria_label: "Report order",
                            onclick: move |_| report_open.set(true),
                            FlagIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                    if order.platform.as_deref() == Some("mostro")
                        && order.status == crate::utils::nip69::OrderStatus::Pending
                        && !order.is_expired()
                    {
                        TakeMostroButton { order: order.clone() }
                    } else {
                        Link {
                            to: Route::MostroOrderDetail { naddr: order.naddr.clone() },
                            class: "px-3 py-1.5 text-xs font-medium border border-border rounded-xl hover:bg-accent transition inline-block",
                            if order.status == crate::utils::nip69::OrderStatus::Pending {
                                "View"
                            } else {
                                "{order.status.as_str()}"
                            }
                        }
                    }
                }
                if *report_open.read() {
                    ReportModal {
                        event_id: order.event_id.clone(),
                        author_pubkey: order.pubkey.clone(),
                        on_close: move |_| report_open.set(false),
                    }
                }
            }
        }
    }
}
