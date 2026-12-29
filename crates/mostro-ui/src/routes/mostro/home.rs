//! Mostro P2P Order Book Home Page (`/mostro`).
//!
//! Redesigned against `docs/ui-design-system.md`:
//! - Split zero-overlap `MostroHeader` with live daemon switcher, health telemetry,
//!   BTC spot pill, unified multi-daemon unread badges, and hub navigation tabs.
//! - Guided 3-step first-time setup readiness card + read-only signer guard.
//! - Taker-first polarity (`BUY BTC` emerald / `SELL BTC` amber) with muted maker captions.
//! - Compact mobile toolbar, inline search, explicit Refresh (`"Updated Xs ago"`),
//!   live-apply Filter `Sheet` (29-currency + `XSL` regional directory), and single-currency
//!   taker-aligned `P2PDepthChart`.
//! - `<lg` responsive card breakpoint, full clickable table rows respecting
//!   `CONTROL_IN_CARD_SELECTOR`, `use_windowed_list_scoped` virtualization, and
//!   full §10C Web-of-Trust compliance (`"Show all orders"` recovery CTA, `NoteFollowReportBanner`,
//!   Daemon / Publisher Trust tooltips).

use crate::components::icons::{
    AlertTriangleIcon, ArrowsExchangeIcon, BitcoinIcon, CheckCircleIcon, CloseIcon, FilterIcon,
    FlagIcon, KeyIcon, MapPinIcon, RefreshIcon, ScrupleIcon, SearchIcon, ShieldIcon,
    StarFilledIcon, WalletIcon, XIcon,
};
use crate::components::mostro::{use_mostro_back_dismiss, TakeMostroButton};
use crate::components::{
    ClientInitializing, DaemonDiscoveryModal, NoteFollowReportBanner, P2PDepthChart,
    P2PDepthChartSkeleton, P2POrderCard, P2POrderCardSkeleton, P2POrderFilters, P2PTypeBadge,
    ReportModal, Sheet, SheetContent, SheetSide, Terms, TermsAcceptanceModal, WotAuthorCue,
    WotTogglePill,
};
use crate::routes::mostro::header::{MostroHeader, MostroHubTab};
use crate::map_query::MapQuery;
use crate::services::{btc_price, payments::yadio};
use crate::stores::mostro::nip78 as mostro_terms;
use crate::stores::mostro::{
    self, ensure_node_relays_connected, parse_node_pubkey, try_get as try_get_mostro_keys,
    MostroNodeConfig, COMMUNITIES, MOSTRO_NODE_CONFIG, MOSTRO_PRIVACY_MODE,
};
use crate::stores::social::wot_store;
use crate::stores::{
    auth_store, nostr_client,
    p2p_store::{self, OrderSortBy, P2PFilterState},
};
use crate::utils::format::format_sats_with_unit;
use crate::utils::nip69::{OrderStatus, OrderType, P2POrder};
#[cfg(feature = "web")]
use dioxus::web::WebEventExt;
use dioxus::prelude::*;
use nostr::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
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

/// Isolated ticking leaf rendering `"Updated Xs ago"` without re-rendering the Order Book.
#[component]
fn UpdatedAgoLabel(updated_at: u64) -> Element {
    let mut now_secs = use_signal(crate::platform::timestamp::now_secs);
    use_future(move || async move {
        loop {
            crate::platform::timer::sleep(Duration::from_secs(10)).await;
            now_secs.set(crate::platform::timestamp::now_secs());
        }
    });
    let elapsed = now_secs.read().saturating_sub(updated_at);
    let label = if elapsed < 10 {
        "Updated just now".to_string()
    } else if elapsed < 60 {
        format!("Updated {elapsed}s ago")
    } else if elapsed < 3600 {
        format!("Updated {}m ago", elapsed / 60)
    } else {
        format!("Updated {}h ago", elapsed / 3600)
    };
    rsx! {
        span { class: "hidden sm:inline text-[11px] text-muted-foreground tabular-nums",
            "{label}"
        }
    }
}

#[component]
pub fn MostroHome() -> Element {
    let nav = use_navigator();
    let toast = consume_toast();
    // Auto-hydrate Mostro keys immediately once the user creates/imports a Funding Key (`C6b`).
    use_effect(move || {
        let funds_ready = *nostrblue_core::stores::onboarding_keys::FUNDS_KEY_READY.read();
        if funds_ready && try_get_mostro_keys().is_none() {
            mostro::keys::init();
        }
    });
    let mut loading = use_signal(|| p2p_store::get_all_cached_orders().is_empty());
    let mut refreshing = use_signal(|| false);
    let mut last_updated_at = use_signal(crate::platform::timestamp::now_secs);
    let mut error = use_signal(|| None::<String>);
    let mut tab = use_signal(|| OrderTab::All);
    let mut filters = use_signal(P2PFilterState::default);
    let mut search_query = use_signal(String::new);
    let mut sort_by = use_signal(|| OrderSortBy::Newest);
    let mut show_filters = use_signal(|| false);
    let mut show_depth_chart = use_signal(|| false);
    let mut show_discover_modal = use_signal(|| false);
    let mut show_terms_modal = use_signal(|| false);
    let mut view_mode = use_signal(|| OrderBookView::Table);
    #[cfg_attr(any(test, feature = "mobile_platform"), allow(unused_mut))]
    let mut is_desktop_lg = use_signal(|| {
        #[cfg(feature = "mobile_platform")]
        {
            false
        }
        #[cfg(all(feature = "web", not(feature = "mobile_platform")))]
        {
            web_sys::window()
                .and_then(|w| w.inner_width().ok())
                .and_then(|v| v.as_f64())
                .is_none_or(|w| w >= 1024.0)
        }
        #[cfg(not(any(feature = "web", feature = "mobile_platform")))]
        {
            true
        }
    });
    // Track Tailwind's `lg` breakpoint (`1024px`) so `OrderBookView::Table` mounts
    // EITHER the desktop table OR mobile cards — never both `.nb-virtual-item`
    // subtrees simultaneously (`M19`).
    #[cfg(not(any(test, feature = "mobile_platform")))]
    {
        use_future(move || async move {
            let mut eval = document::eval(
                r#"
                if (typeof window.__nbMostroLgCleanup === "function") {
                    window.__nbMostroLgCleanup();
                }
                const mq = typeof window.matchMedia === "function"
                    ? window.matchMedia("(min-width: 1024px)")
                    : null;
                dioxus.send(Boolean(mq ? mq.matches : (window.innerWidth || 1024) >= 1024));
                if (mq) {
                    const onChange = (e) => dioxus.send(Boolean(e.matches));
                    if (typeof mq.addEventListener === "function") {
                        mq.addEventListener("change", onChange);
                        window.__nbMostroLgCleanup = () => mq.removeEventListener("change", onChange);
                    } else if (typeof mq.addListener === "function") {
                        mq.addListener(onChange);
                        window.__nbMostroLgCleanup = () => mq.removeListener(onChange);
                    }
                }
                await new Promise(() => {});
                "#,
            );
            while let Ok(matches) = eval.recv::<bool>().await {
                if *is_desktop_lg.peek() != matches {
                    is_desktop_lg.set(matches);
                }
            }
        });
        use_drop(move || {
            let _ = document::eval(
                r#"
                if (typeof window.__nbMostroLgCleanup === "function") {
                    window.__nbMostroLgCleanup();
                    window.__nbMostroLgCleanup = null;
                }
                "#,
            );
        });
    }
    let mut wot_only = use_signal(|| false);
    let mut retrying_index_order = use_signal(|| false);
    let mut switching_community = use_signal(|| Option::<String>::None);
    let mut scruple_health =
        use_signal(|| Option::<nostrblue_services_api::scruple_electrum::ScrupleHealth>::None);
    let mut scruple_health_fetched = use_signal(|| false);
    let reload_guard = crate::hooks::use_stale_guard();

    // Register overlays with Android/mobile back navigation.
    use_mostro_back_dismiss(
        *show_filters.read(),
        EventHandler::new(move |_| show_filters.set(false)),
    );
    use_mostro_back_dismiss(
        *show_discover_modal.read(),
        EventHandler::new(move |_| show_discover_modal.set(false)),
    );

    let node_cfg = MOSTRO_NODE_CONFIG.read().clone();
    let daemon_pk_opt: Option<PublicKey> = node_cfg
        .as_ref()
        .and_then(|n| parse_node_pubkey(&n.pubkey).ok());
    let has_daemon_config = daemon_pk_opt.is_some();
    let is_authenticated = auth_store::is_authenticated();
    let has_signer = is_authenticated && *nostr_client::HAS_SIGNER.read();
    let terms_accepted = *mostro_terms::P2P_TERMS_ACCEPTED.read();
    let mostro_keys_ready = try_get_mostro_keys().is_some();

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
        (orderbook_relays, nip65_relays)
    }));
    let (orderbook_relays, nip65_relays) = relay_sets.read().clone();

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
                if let Err(e) = p2p_store::fetch_all_orders().await {
                    if !reload_guard.is_stale(stamp)
                        && p2p_store::get_all_cached_orders().is_empty()
                    {
                        error.set(Some(e));
                    }
                } else if !reload_guard.is_stale(stamp) {
                    last_updated_at.set(crate::platform::timestamp::now_secs());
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
                .since(crate::stores::mostro::client::live_since_timestamp()),
        );
        crate::hooks::use_relay_subscription_to(
            live_filter,
            None,
            orderbook_relays,
            move |event: &nostr::event::Event| {
                p2p_store::upsert_order_from_event(event);
                crate::stores::mostro::reconciliation::reconcile_order_event(event);
                last_updated_at.set(crate::platform::timestamp::now_secs());
            },
        );
    }

    // 2. Daemon NIP-65 relay list subscription targeted at daemon + indexer relays.
    {
        let nip65_filter = daemon_pk_opt.map(|pk| {
            Filter::new()
                .kind(Kind::Custom(10002))
                .author(pk)
                .since(crate::stores::mostro::client::live_since_timestamp())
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

    // Single-source-of-truth filtered order book memo returning `(Rc<Vec<P2POrder>>, wot_hid_any)`.
    let filtered_bundle: Memo<(Rc<Vec<P2POrder>>, bool)> = use_memo(move || {
        let active_daemon_hex = MOSTRO_NODE_CONFIG
            .read()
            .as_ref()
            .and_then(|n| parse_node_pubkey(&n.pubkey).ok())
            .map(|pk| pk.to_hex());

        let all_orders = p2p_store::get_all_cached_orders();
        let current_tab = *tab.read();
        let mut current_filters = filters.read().clone();
        let current_sort = *sort_by.read();
        let only_mostro = *mostro_only.read();
        let apply_wot = !only_mostro && *wot_only.read();
        let q = search_query.read().trim().to_ascii_lowercase();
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

        // Hide non-Mostro `y` platforms & closed statuses in `This Daemon` scope.
        if only_mostro {
            current_filters.platform = None;
            current_filters.status = Some(OrderStatus::Pending);
            result.retain(|o| {
                o.platform.as_deref() == Some("mostro")
                    && o.status == OrderStatus::Pending
                    && active_daemon_hex
                        .as_deref()
                        .is_none_or(|pk_hex| o.pubkey.eq_ignore_ascii_case(pk_hex))
            });
        }

        if !current_filters.is_empty() || current_filters.status.is_some() {
            result = p2p_store::filter_orders(&result, &current_filters);
        }

        // Inline quick search across currency, payment methods, instance/platform, and order ID.
        if !q.is_empty() {
            result.retain(|o| {
                o.currency.to_ascii_lowercase().contains(&q)
                    || o.payment_methods
                        .iter()
                        .any(|m| m.to_ascii_lowercase().contains(&q))
                    || o.instance_name
                        .as_deref()
                        .is_some_and(|i| i.to_ascii_lowercase().contains(&q))
                    || o.platform
                        .as_deref()
                        .is_some_and(|p| p.to_ascii_lowercase().contains(&q))
                    || o.order_id.to_ascii_lowercase().contains(&q)
            });
        }

        // Hide expired orders
        result.retain(|o| o.expires_at.is_none() || o.time_remaining().is_some());

        // Apply Web of Trust filter last so we can accurately detect §10C empty-recovery.
        let mut wot_hid_any = false;
        if apply_wot && wot_store::is_wot_active() {
            let pre_len = result.len();
            let min_score = wot_store::configured_min_score();
            result.retain(|o| {
                wot_store::get_trust_snapshot(&o.pubkey)
                    .verdict(min_score)
                    .is_known()
                    .unwrap_or(true)
            });
            wot_hid_any = pre_len > 0 && result.is_empty();
        }

        p2p_store::sort_orders(&mut result, current_sort);
        (Rc::new(result), wot_hid_any)
    });

    let (orders_rc, wot_hid_all) = filtered_bundle.read().clone();
    let order_count = orders_rc.len();

    // Windowed virtualized list for smooth rendering on large books.
    let list_id = use_hook(|| format!("nb-mostro-book-{}", uuid::Uuid::new_v4()));
    let head_key = orders_rc.first().map(|o| o.naddr.clone());
    let book_window = crate::hooks::use_windowed_list_scoped(
        order_count,
        head_key,
        Some(list_id.clone()),
        crate::hooks::WindowConfig::COMPACT,
    );
    let visible_orders = &orders_rc[book_window.range()];

    // Quick-currency pills + conditional auto-promotion of `XSL / BTC` pill
    let xsl_active = filters
        .read()
        .currency
        .as_deref()
        .is_some_and(nostrblue_mostro::scruple::is_scruple_currency);
    // Reactively hydrate Scruple Electrum health whenever XSL filter becomes active
    // via pill, Filter Sheet, or direct state (`M18`).
    use_effect(use_reactive!(|xsl_active| {
        if xsl_active && !*scruple_health_fetched.peek() {
            scruple_health_fetched.set(true);
            let url = crate::stores::ui::p2p_settings::effective_scruple_electrum_url();
            spawn(async move {
                if let Ok(h) = nostrblue_services_api::scruple_electrum::get_health(&url).await {
                    scruple_health.set(Some(h));
                }
            });
        }
    }));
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

    let trigger_manual_refresh = move |_| {
        if *refreshing.peek() {
            return;
        }
        let stamp = reload_guard.bump();
        refreshing.set(true);
        error.set(None);
        spawn(async move {
            ensure_node_relays_connected().await;
            if let Err(e) = p2p_store::fetch_all_orders().await {
                if !reload_guard.is_stale(stamp) && p2p_store::get_all_cached_orders().is_empty() {
                    error.set(Some(e));
                }
            } else if !reload_guard.is_stale(stamp) {
                last_updated_at.set(crate::platform::timestamp::now_secs());
            }
            if !reload_guard.is_stale(stamp) {
                refreshing.set(false);
                loading.set(false);
            }
        });
    };

    let in_maintenance = node_cfg.as_ref().is_some_and(|n| n.maintenance_mode);
    let show_network_meta = !*mostro_only.read();
    let active_filter_chips = collect_active_filter_chips(&filters.read(), *mostro_only.read());
    let has_search = !search_query.read().trim().is_empty();

    // Non-flashing Guided 3-Step Setup Card: only show after client & terms have hydrated
    // for a signer-enabled session that still needs Terms, Funding Key, or Daemon selection.
    let terms_done = terms_accepted == Some(true);
    let show_guided_setup = *nostr_client::CLIENT_INITIALIZED.read()
        && has_signer
        && terms_accepted.is_some()
        && (!terms_done || !mostro_keys_ready || !has_daemon_config);

    let nav_for_retry = nav;

    rsx! {
        div { class: "bg-background",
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

            if *show_terms_modal.read() {
                TermsAcceptanceModal {
                    terms: Terms::MostroTrading,
                    on_accept: move |_| show_terms_modal.set(false),
                }
            }

            // Slide-Over Live-Apply Filters Sheet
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
                        div { class: "flex-1 min-h-0",
                            P2POrderFilters {
                                filters,
                                this_daemon_scope: *mostro_only.read(),
                                matching_count: Some(order_count),
                                sort_by: Some(sort_by),
                                on_apply: move |_| show_filters.set(false),
                                on_clear: move |_| {
                                    wot_only.set(false);
                                    search_query.set(String::new());
                                },
                            }
                        }
                    }
                }
            }

            div { class: "max-w-6xl mx-auto px-3 sm:px-4 pt-3 space-y-2.5",
                // Read-only / Logged-out browsing notice
                if *nostr_client::CLIENT_INITIALIZED.read() && !has_signer {
                    div { class: "px-3.5 py-2.5 rounded-2xl border border-border bg-muted/40 text-xs text-muted-foreground flex items-center justify-between gap-2 flex-wrap",
                        div { class: "flex items-center gap-2 min-w-0",
                            ShieldIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                            span {
                                if is_authenticated {
                                    "Read-only session — sign in with a signing key (NIP-07 / nsec / Amber) to create or take Mostro orders."
                                } else {
                                    "Browse open P2P liquidity freely — sign in with a signer to create or take orders via Mostro escrow."
                                }
                            }
                        }
                    }
                }

                // Guided 3-Step First-Time Setup Card (non-flashing)
                if show_guided_setup {
                    section { class: "rounded-2xl border border-primary/30 bg-card p-4 sm:p-5 space-y-3.5",
                        div { class: "flex items-center justify-between gap-2 flex-wrap",
                            div { class: "space-y-0.5",
                                h2 { class: "text-sm font-bold text-foreground", "Get Ready to Trade on Mostro" }
                                p { class: "text-xs text-muted-foreground",
                                    "Complete these quick one-time steps for non-custodial P2P Bitcoin escrow."
                                }
                            }
                            span { class: "text-[11px] font-semibold px-2.5 py-0.5 rounded-full bg-primary/12 text-primary tabular-nums",
                                {
                                    let done = usize::from(terms_done)
                                        + usize::from(mostro_keys_ready)
                                        + usize::from(has_daemon_config);
                                    format!("{done} / 3 Ready")
                                }
                            }
                        }

                        div { class: "grid grid-cols-1 md:grid-cols-3 gap-2.5",
                            // Step 1: P2P Terms
                            div {
                                class: if terms_done {
                                    "p-3 rounded-xl border border-emerald-500/30 bg-emerald-500/8 space-y-2"
                                } else {
                                    "p-3 rounded-xl border border-border bg-muted/30 space-y-2"
                                },
                                div { class: "flex items-center justify-between gap-2",
                                    span { class: "text-xs font-semibold text-foreground", "1. P2P Trading Terms" }
                                    if terms_done {
                                        CheckCircleIcon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                                    }
                                }
                                p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                    "Acknowledge peer-to-peer escrow and dispute rules."
                                }
                                if !terms_done {
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                                        onclick: move |_| show_terms_modal.set(true),
                                        "Review & Accept"
                                    }
                                }
                            }

                            // Step 2: 24-Word Funding Key / Mostro Identity
                            div {
                                class: if mostro_keys_ready {
                                    "p-3 rounded-xl border border-emerald-500/30 bg-emerald-500/8 space-y-2"
                                } else {
                                    "p-3 rounded-xl border border-border bg-muted/30 space-y-2"
                                },
                                div { class: "flex items-center justify-between gap-2",
                                    span { class: "text-xs font-semibold text-foreground", "2. 24-Word Funding Key" }
                                    if mostro_keys_ready {
                                        CheckCircleIcon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                                    }
                                }
                                p { class: "text-[11px] text-muted-foreground leading-relaxed",
                                    "Derives your Mostro trade keys (m/44'/1237'/38383'/0/0) alongside your wallets."
                                }
                                if !mostro_keys_ready {
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 transition cursor-pointer",
                                        onclick: move |_| {
                                            if let Some(port) = nostrblue_core::lifecycle::mostro_host_port() {
                                                port.open_funds_key_modal();
                                            }
                                            mostro::keys::init();
                                        },
                                        KeyIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Set Up Funding Key"
                                    }
                                }
                            }

                            // Step 3: Pick Community Daemon
                            div {
                                class: if has_daemon_config {
                                    "p-3 rounded-xl border border-emerald-500/30 bg-emerald-500/8 space-y-2"
                                } else {
                                    "p-3 rounded-xl border border-border bg-muted/30 space-y-2"
                                },
                                div { class: "flex items-center justify-between gap-2",
                                    span { class: "text-xs font-semibold text-foreground", "3. Choose Mostro Daemon" }
                                    if has_daemon_config {
                                        CheckCircleIcon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                                    }
                                }
                                div { class: "flex flex-wrap gap-1",
                                    for community in COMMUNITIES.iter().take(4) {
                                        {
                                            let pk = community.pubkey.to_string();
                                            let region = community.region.to_string();
                                            let relays: Vec<String> =
                                                community.relays.iter().map(|s| (*s).to_string()).collect();
                                            let is_busy = switching_community.read().as_deref() == Some(community.pubkey);
                                            rsx! {
                                                button {
                                                    key: "comm-{community.pubkey}",
                                                    r#type: "button",
                                                    disabled: switching_community.read().is_some(),
                                                    class: "px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                                                    onclick: move |_| {
                                                        let pk = pk.clone();
                                                        let region = region.clone();
                                                        let relays = relays.clone();
                                                        switching_community.set(Some(pk.clone()));
                                                        spawn(async move {
                                                            match MostroNodeConfig::new(pk, relays, Some(region)) {
                                                                Ok(cfg) => {
                                                                    if let Err(e) = mostro::discovery::switch_active_daemon(cfg, None, true).await {
                                                                        toast.error(
                                                                            "Failed to switch daemon".to_string(),
                                                                            ToastOptions::new()
                                                                                .description(e)
                                                                                .duration(Duration::from_secs(5)),
                                                                        );
                                                                    }
                                                                }
                                                                Err(e) => {
                                                                    toast.error(
                                                                        "Invalid daemon config".to_string(),
                                                                        ToastOptions::new()
                                                                            .description(e)
                                                                            .duration(Duration::from_secs(5)),
                                                                    );
                                                                }
                                                            }
                                                            switching_community.set(None);
                                                        });
                                                    },
                                                    if is_busy { "Connecting…" } else { "{community.region}" }
                                                }
                                            }
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-2 py-1 rounded-lg bg-primary/12 text-primary text-[11px] font-semibold hover:bg-primary/20 transition cursor-pointer",
                                        onclick: move |_| show_discover_modal.set(true),
                                        "Browse All…"
                                    }
                                }
                            }
                        }
                    }
                }

                // Daemon Health / Retry / Maintenance / Legacy / Cashu Alerts Stack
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
                                        let nav_inner = nav_for_retry;
                                        retrying_index_order.set(true);
                                        spawn(async move {
                                            match crate::stores::mostro::pending_retry::execute_retry().await {
                                                Ok(order_id) => {
                                                    let _ = nav_inner.push(crate::route_paths::mostro_trade_detail(&(order_id)));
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

                // Compact Order Book Control Bar
                div { class: "rounded-2xl border border-border bg-card p-2.5 sm:p-3 space-y-2",
                    // Row A: Taker Side Tabs + Scope Switcher + WoT + Refresh
                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                        div { class: "inline-flex items-center p-0.5 rounded-xl bg-muted/70 border border-border/60 gap-0.5",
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

                            UpdatedAgoLabel { updated_at: *last_updated_at.read() }

                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 p-1.5 rounded-full border border-border bg-background hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                                title: "Refresh order book",
                                aria_label: "Refresh order book",
                                disabled: *refreshing.read(),
                                onclick: trigger_manual_refresh,
                                RefreshIcon {
                                    class: if *refreshing.read() {
                                        "w-3.5 h-3.5 animate-spin".to_string()
                                    } else {
                                        "w-3.5 h-3.5".to_string()
                                    },
                                }
                            }

                            span { class: "text-xs font-mono text-muted-foreground tabular-nums px-1",
                                "{order_count}"
                            }
                        }
                    }

                    // Row B: Quick Search + Scrollable Currency Pills + Filters + Depth + View/Sort
                    div { class: "flex items-center justify-between gap-2 flex-wrap pt-2 border-t border-border/60",
                        div { class: "flex items-center gap-1.5 flex-1 min-w-[200px] overflow-x-auto scrollbar-hide",
                            // Compact inline search
                            div { class: "relative w-36 sm:w-44 shrink-0",
                                SearchIcon { class: "w-3.5 h-3.5 text-muted-foreground absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                                input {
                                    r#type: "text",
                                    class: "w-full pl-7 pr-6 py-1 rounded-full bg-muted/60 border border-border/60 text-xs text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                    placeholder: "Search…",
                                    aria_label: "Search orders by currency or payment method",
                                    value: "{search_query}",
                                    oninput: move |e| search_query.set(e.value()),
                                }
                                if has_search {
                                    button {
                                        r#type: "button",
                                        class: "absolute right-1.5 top-1/2 -translate-y-1/2 p-0.5 text-muted-foreground hover:text-foreground cursor-pointer",
                                        aria_label: "Clear search",
                                        onclick: move |_| search_query.set(String::new()),
                                        XIcon { class: "w-3 h-3".to_string() }
                                    }
                                }
                            }

                            // Quick currency pills (hidden on <640px where Filter Sheet owns currency)
                            div { class: "hidden sm:flex items-center gap-1 shrink-0",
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
                                                    let cur_state = filters.peek().currency.clone();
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
                            }

                            if show_xsl_pill {
                                button {
                                    r#type: "button",
                                    class: if xsl_active {
                                        "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-semibold bg-teal-600 text-white transition cursor-pointer shrink-0"
                                    } else {
                                        "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-semibold border border-teal-500/40 text-teal-700 dark:text-teal-300 hover:bg-teal-500/10 transition cursor-pointer shrink-0"
                                    },
                                    title: "Filter order book to Scruple (XSL) ↔ BTC market",
                                    onclick: move |_| {
                                        if xsl_active {
                                            filters.write().currency = None;
                                        } else {
                                            filters.write().currency = Some("XSL".to_string());
                                        }
                                    },
                                    ScrupleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                    span { "XSL" }
                                }
                            }

                            button {
                                r#type: "button",
                                class: if !active_filter_chips.is_empty() {
                                    "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-semibold bg-primary/12 text-primary border border-primary/35 hover:bg-primary/20 transition cursor-pointer shrink-0"
                                } else {
                                    "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium border border-border text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0"
                                },
                                onclick: move |_| show_filters.set(true),
                                FilterIcon { class: "w-3.5 h-3.5".to_string() }
                                span { "Filters" }
                                if !active_filter_chips.is_empty() {
                                    span { class: "px-1.5 py-0.5 rounded-full bg-primary text-primary-foreground text-[10px] font-bold leading-none tabular-nums",
                                        "{active_filter_chips.len()}"
                                    }
                                }
                            }

                            button {
                                r#type: "button",
                                class: if *show_depth_chart.read() {
                                    "px-2.5 py-1 rounded-full text-xs font-semibold bg-accent text-foreground border border-border transition cursor-pointer shrink-0"
                                } else {
                                    "px-2.5 py-1 rounded-full text-xs font-medium border border-border text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0"
                                },
                                onclick: move |_| show_depth_chart.toggle(),
                                "Depth"
                            }
                        }

                        div { class: "hidden sm:flex items-center gap-2 shrink-0",
                            // Desktop Table / Cards switch (`>=lg` only; `<lg` always renders Cards)
                            div { class: "hidden lg:inline-flex rounded-xl border border-border overflow-hidden text-xs",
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
                                onclick: move |_| {
                                    filters.write().clear();
                                    wot_only.set(false);
                                    search_query.set(String::new());
                                },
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
                                    span { class: "inline-flex items-center gap-1.5 font-semibold text-teal-700 dark:text-teal-300",
                                        ScrupleIcon { class: "w-4 h-4 shrink-0".to_string() }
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
                                if has_signer && !in_maintenance {
                                    Link {
                                        to: crate::route_paths::mostro_create_order_with_currency(None, Some("XSL")),
                                        class: "px-3 py-1.5 rounded-xl bg-teal-600 hover:bg-teal-700 text-white font-semibold shrink-0 transition",
                                        "Create XSL Order"
                                    }
                                }
                            }
                        }
                    }
                }

                // Single-Currency Taker-Aligned Market Depth Chart
                if *show_depth_chart.read() {
                    div { class: "space-y-2",
                        if *loading.read() && orders_rc.is_empty() {
                            P2PDepthChartSkeleton {}
                        } else {
                            P2PDepthChart {
                                orders: (*orders_rc).clone(),
                                selected_currency: filters.read().currency.clone(),
                            }
                        }
                    }
                }

                // Main Order Book Surface
                if !*nostr_client::CLIENT_INITIALIZED.read() {
                    ClientInitializing {}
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
                            onclick: trigger_manual_refresh,
                            RefreshIcon { class: "w-4 h-4".to_string() }
                            "Retry"
                        }
                    }
                } else if orders_rc.is_empty() {
                    div { class: "rounded-2xl bg-card border border-border/60 p-8 sm:p-10 text-center space-y-3",
                        div { class: "w-14 h-14 mx-auto rounded-full nb-orb-surface flex items-center justify-center text-primary",
                            ArrowsExchangeIcon { class: "w-7 h-7".to_string() }
                        }
                        h3 { class: "text-base font-bold text-foreground",
                            if wot_hid_all {
                                "No orders from your Web of Trust"
                            } else {
                                "No matching orders right now"
                            }
                        }
                        p { class: "text-xs sm:text-sm text-muted-foreground max-w-md mx-auto leading-relaxed",
                            if wot_hid_all {
                                "Web of Trust filtering hid orders published by daemons outside your current trust network."
                            } else {
                                "Adjust your filters, switch daemons, explore All Networks, or publish a new order."
                            }
                        }
                        div { class: "flex items-center justify-center gap-2 flex-wrap pt-1",
                            if wot_hid_all {
                                button {
                                    r#type: "button",
                                    class: "px-3.5 py-2 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer",
                                    onclick: move |_| wot_only.set(false),
                                    "Show all orders"
                                }
                            }
                            if !active_filter_chips.is_empty()
                                || *tab.read() != OrderTab::All
                                || has_search
                                || *wot_only.read()
                            {
                                button {
                                    r#type: "button",
                                    class: "px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold transition cursor-pointer",
                                    onclick: move |_| {
                                        tab.set(OrderTab::All);
                                        filters.write().clear();
                                        search_query.set(String::new());
                                        wot_only.set(false);
                                    },
                                    "Reset Filters"
                                }
                            }
                            if has_signer && !in_maintenance {
                                Link {
                                    to: crate::route_paths::mostro_create_order(None),
                                    class: "px-3.5 py-2 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition",
                                    "Create Order"
                                }
                            }
                        }
                    }
                } else {
                    div { id: "{list_id}",
                        if *view_mode.read() == OrderBookView::Table && *is_desktop_lg.read() {
                            // Desktop order-book table (`>=lg` only; avoids double-mounting `.nb-virtual-item` with mobile cards, `M19`)
                            div { class: "rounded-2xl border border-border bg-card overflow-hidden",
                                div { class: "overflow-x-auto",
                                    table { class: "w-full text-left border-collapse",
                                        thead { class: "border-b border-border bg-muted/40 text-[11px] uppercase tracking-wider text-muted-foreground",
                                            tr {
                                                th { class: "py-3 pl-4 pr-3 font-semibold", "Taker Action" }
                                                th { class: "py-3 px-3 font-semibold", "Amount" }
                                                th { class: "py-3 px-3 font-semibold", "BTC / Premium" }
                                                th { class: "py-3 px-3 font-semibold", "Payment" }
                                                th { class: "py-3 px-3 font-semibold", "Reputation" }
                                                th { class: "py-3 pl-3 pr-4 font-semibold text-right", "Action" }
                                            }
                                        }
                                        tbody { class: "divide-y divide-border/70 text-sm",
                                            if book_window.top_spacer_px > 0.0 {
                                                tr { aria_hidden: "true",
                                                    td { colspan: "6", style: "height: {book_window.top_spacer_px:.0}px; padding: 0;" }
                                                }
                                            }
                                            for (offset, order) in visible_orders.iter().enumerate() {
                                                OrderBookRow {
                                                    key: "{order.naddr}",
                                                    order: order.clone(),
                                                    virtual_index: book_window.start + offset,
                                                    show_network_meta,
                                                }
                                            }
                                            if book_window.bottom_spacer_px > 0.0 {
                                                tr { aria_hidden: "true",
                                                    td { colspan: "6", style: "height: {book_window.bottom_spacer_px:.0}px; padding: 0;" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        } else {
                            div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                                if book_window.top_spacer_px > 0.0 {
                                    div {
                                        class: "md:col-span-2",
                                        aria_hidden: "true",
                                        style: "height: {book_window.top_spacer_px:.0}px;",
                                    }
                                }
                                for (offset, order) in visible_orders.iter().enumerate() {
                                    div {
                                        key: "{order.naddr}",
                                        class: "nb-virtual-item",
                                        "data-virtual-index": "{book_window.start + offset}",
                                        P2POrderCard {
                                            order: order.clone(),
                                            show_network_meta,
                                        }
                                    }
                                }
                                if book_window.bottom_spacer_px > 0.0 {
                                    div {
                                        class: "md:col-span-2",
                                        aria_hidden: "true",
                                        style: "height: {book_window.bottom_spacer_px:.0}px;",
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
    RangeOnly,
}

fn collect_active_filter_chips(f: &P2PFilterState, this_daemon: bool) -> Vec<(FilterChipKey, String)> {
    let mut chips = Vec::new();
    if let Some(ref cur) = f.currency {
        chips.push((FilterChipKey::Currency, format!("Currency: {cur}")));
    }
    if !this_daemon
        && let Some(st) = f.status
        && st != OrderStatus::Pending
    {
        chips.push((FilterChipKey::Status, format!("Status: {}", st.as_str())));
    }
    if f.min_amount.is_some() || f.max_amount.is_some() {
        let min_s = f.min_amount.map(|v| format!("{v:.0}")).unwrap_or_else(|| "0".to_string());
        let max_s = f.max_amount.map(|v| format!("{v:.0}")).unwrap_or_else(|| "∞".to_string());
        chips.push((FilterChipKey::AmountRange, format!("Amount: {min_s}–{max_s}")));
    }
    if f.range_only {
        chips.push((FilterChipKey::RangeOnly, "Range only".to_string()));
    }
    if let Some(r) = f.min_rating {
        chips.push((FilterChipKey::MinRating, format!("Rating: {r:.1}+")));
    }
    if let Some(net) = f.network {
        chips.push((FilterChipKey::Network, format!("Network: {}", net.as_str())));
    }
    if let Some(layer) = f.layer {
        chips.push((FilterChipKey::Layer, format!("Escrow: {}", layer.as_str())));
    }
    if let Some(ref pm) = f.payment_method {
        chips.push((FilterChipKey::PaymentMethod, format!("Pay: {pm}")));
    }
    if !this_daemon
        && let Some(ref plat) = f.platform
    {
        chips.push((FilterChipKey::Platform, format!("Platform: {plat}")));
    }
    chips
}

fn clear_single_filter(f: &mut P2PFilterState, key: FilterChipKey) {
    match key {
        FilterChipKey::Currency => f.currency = None,
        FilterChipKey::Status => f.status = Some(OrderStatus::Pending),
        FilterChipKey::AmountRange => {
            f.min_amount = None;
            f.max_amount = None;
        }
        FilterChipKey::MinRating => f.min_rating = None,
        FilterChipKey::Network => f.network = None,
        FilterChipKey::Layer => f.layer = None,
        FilterChipKey::PaymentMethod => f.payment_method = None,
        FilterChipKey::Platform => f.platform = None,
        FilterChipKey::RangeOnly => f.range_only = false,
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
fn OrderBookRow(order: P2POrder, virtual_index: usize, show_network_meta: bool) -> Element {
    let nav = use_navigator();
    let mut report_open = use_signal(|| false);
    use_mostro_back_dismiss(
        *report_open.read(),
        EventHandler::new(move |_| report_open.set(false)),
    );
    let is_xsl = nostrblue_mostro::scruple::is_scruple_currency(&order.currency);
    let is_taker_buying = order.order_type == OrderType::Sell;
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
        match order.fiat_amount {
            crate::utils::nip69::FiatAmount::Range { min, max } => {
                let prem = order.premium.unwrap_or(0.0);
                match (
                    nostrblue_mostro::sats_from_fiat_with_premium(min, price, prem),
                    nostrblue_mostro::sats_from_fiat_with_premium(max, price, prem),
                ) {
                    (Some(min_s), Some(max_s)) => format!(
                        "~{} – {}",
                        format_sats_with_unit(min_s),
                        format_sats_with_unit(max_s)
                    ),
                    _ => format!("~{}", format_sats_with_unit(order.calc_sats_at_rate(price))),
                }
            }
            crate::utils::nip69::FiatAmount::Fixed(_) => {
                let sats = order.calc_sats_at_rate(price);
                format!("~{}", format_sats_with_unit(sats))
            }
        }
    } else {
        "Market".to_string()
    };
    let (prem_text, prem_cls) = if let Some(spx) = implied_sats_per_xsl {
        (format!("{spx} sats/XSL"), "text-teal-700 dark:text-teal-300")
    } else {
        match order.premium {
            Some(p) if p > 0.0 => (format!("+{p:.1}%"), "text-amber-600 dark:text-amber-400"),
            Some(p) if p < 0.0 => (format!("{p:.1}%"), "text-emerald-600 dark:text-emerald-400"),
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

    let row_target = crate::route_paths::mostro_order_detail(&(order.naddr.clone()));
    let on_row_click = move |_evt: MouseEvent| {
        #[cfg(feature = "web")]
        {
            if crate::platform::dom::target_matches(
                _evt.data.as_web_event().as_ref(),
                crate::platform::dom::CONTROL_IN_CARD_SELECTOR,
            ) {
                return;
            }
        }
        let _ = nav.push(row_target.clone());
    };

    rsx! {
        tr {
            class: "nb-virtual-item hover:bg-accent/35 transition-colors cursor-pointer",
            "data-virtual-index": "{virtual_index}",
            onclick: on_row_click,
            td { class: "py-3 pl-4 pr-3 whitespace-nowrap",
                div { class: "space-y-1",
                    div { class: "flex items-center gap-1.5",
                        P2PTypeBadge { order_type: order.order_type }
                        if is_mine {
                            span { class: "inline-flex items-center gap-0.5 px-1.5 py-0.5 text-[10px] font-semibold bg-primary/15 text-primary rounded-full",
                                CheckCircleIcon { class: "w-3 h-3".to_string() }
                                "Yours"
                            }
                        }
                        if show_network_meta {
                            span {
                                title: "Daemon / Publisher Web of Trust",
                                WotAuthorCue { author_pubkey: order.pubkey.clone() }
                            }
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
                    p { class: "text-[11px] text-muted-foreground",
                        if is_taker_buying { "Maker sells BTC" } else { "Maker buys BTC" }
                    }
                    if show_network_meta {
                        NoteFollowReportBanner { event_id: order.event_id.clone() }
                    }
                }
            }
            td { class: "py-3 px-3 whitespace-nowrap font-semibold tabular-nums",
                Link {
                    to: crate::route_paths::mostro_order_detail(&(order.naddr.clone())),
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
                        span {
                            onclick: move |e| e.stop_propagation(),
                            Link {
                                to: crate::route_paths::maps_with_query(&(MapQuery::geohash(&g).with_label("F2F Trade Area"))),
                                class: "inline-flex items-center gap-0.5 px-1.5 py-0.5 text-[11px] bg-muted hover:bg-accent rounded-lg font-mono text-foreground transition",
                                MapPinIcon { class: "w-3 h-3 text-primary shrink-0".to_string() }
                                "{g}"
                            }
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
                            title: "Report suspicious order or daemon publisher (NIP-56)",
                            aria_label: "Report order publisher",
                            onclick: move |e| {
                                e.stop_propagation();
                                report_open.set(true);
                            },
                            FlagIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                    if order.platform.as_deref() == Some("mostro")
                        && order.status == OrderStatus::Pending
                        && !order.is_expired()
                    {
                        TakeMostroButton { order: order.clone() }
                    } else {
                        Link {
                            to: crate::route_paths::mostro_order_detail(&(order.naddr.clone())),
                            class: "px-3 py-1.5 text-xs font-medium border border-border rounded-xl hover:bg-accent transition inline-block",
                            if order.status == OrderStatus::Pending {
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
