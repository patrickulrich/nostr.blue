//! Shared NIP-69 / Mostro Order Detail body.
//!
//! Rendered by both `MostroOrderDetail` (`/mostro/order/:naddr`) and
//! `P2POrderViewer` (`/<naddr>`) so both entry points stay 100% consistent.

use crate::components::icons::{
    AlertTriangleIcon, ArrowRightLineIcon, ArrowsExchangeIcon, BitcoinIcon, CheckCircleIcon,
    ClockIcon, ExternalLinkIcon, FlagIcon, MapPinIcon, RefreshIcon, ShieldIcon, StarFilledIcon,
    WalletIcon,
};
use crate::components::mostro::TakeMostroButton;
use crate::components::{
    NoteFollowReportBanner, P2PLayerBadge, P2PNetworkBadge, P2PStatusBadge, P2PTypeBadge,
    ProfileTrustBadge, ProfileTrustSheet, ReportModal, UserAvatar,
};
use crate::map_query::MapQuery;
use crate::services::btc_price;
use crate::stores::mostro::i18n;
use crate::stores::{auth_store, mostro, nostr_client, profiles};
use crate::utils::duration::format_duration_verbose;
use crate::utils::format::{format_sats_with_unit, truncate_pubkey};
use crate::utils::nip69::{OrderStatus, OrderType, P2POrder};
use crate::utils::time::format_relative_time;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::types::time::Timestamp;
use std::time::Duration;

/// Isolated ticking leaf for order expiration countdown so ticking never
/// re-renders the full order detail view.
#[component]
fn OrderExpiryCountdown(expires_at: u64) -> Element {
    let mut now_secs = use_signal(crate::platform::timestamp::now_secs);
    use_future(move || async move {
        loop {
            let cur = *now_secs.peek();
            if cur >= expires_at {
                break;
            }
            let remaining = expires_at.saturating_sub(cur);
            let step = if remaining <= 300 { 1 } else { 30 };
            crate::platform::timer::sleep(Duration::from_secs(step)).await;
            now_secs.set(crate::platform::timestamp::now_secs());
        }
    });
    let remaining = expires_at.saturating_sub(*now_secs.read());
    if remaining == 0 {
        rsx! {
            p { class: "font-semibold text-destructive", {i18n::tr("mostro.expired")} }
        }
    } else {
        rsx! {
            p {
                class: if remaining < 3600 {
                    "inline-flex items-center gap-1 font-semibold text-destructive tabular-nums"
                } else {
                    "inline-flex items-center gap-1 font-medium text-foreground tabular-nums"
                },
                ClockIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                "{format_duration_verbose(remaining)}"
            }
        }
    }
}

#[component]
pub fn OrderDetailBody(order: P2POrder) -> Element {
    let nav = navigator();
    let toast = consume_toast();
    let mut recovering = use_signal(|| false);
    let mut trust_sheet_open = use_signal(|| false);
    let mut report_open = use_signal(|| false);
    let ore_stats = use_signal(|| Option::<crate::services::brainstorm::PubkeyStatsResponse>::None);

    crate::components::mostro::use_mostro_back_dismiss(
        *trust_sheet_open.read(),
        use_callback(move |()| trust_sheet_open.set(false)),
    );
    crate::components::mostro::use_mostro_back_dismiss(
        *report_open.read(),
        use_callback(move |()| report_open.set(false)),
    );

    // Queue kind-0 profile hydration for the daemon / publisher pubkey.
    {
        let publisher_pk = order.pubkey.clone();
        use_effect(use_reactive!(|publisher_pk| {
            if !publisher_pk.is_empty() {
                profiles::queue_profile_request(publisher_pk);
            }
        }));
    }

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

    let trade = mostro::find_by_order_id(&order.order_id);
    let ledger_entries = mostro::creation_ledger::entries_for_order(&order.order_id);
    let is_owned = trade.is_some() || !ledger_entries.is_empty();
    let is_maker = trade
        .as_ref()
        .is_some_and(|t| t.role == mostro::TradeRole::Maker)
        || ledger_entries
            .iter()
            .any(|e| e.role == mostro::TradeRole::Maker);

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
        "Market rate".to_string()
    };
    let premium_display = order.premium.map(|p| {
        if p >= 0.0 {
            format!("+{p:.1}%")
        } else {
            format!("{p:.1}%")
        }
    });

    let is_mostro = order.platform.as_deref() == Some("mostro");
    let is_pending = order.status == OrderStatus::Pending && !order.is_expired();
    let is_taker_buying_btc = order.order_type == OrderType::Sell;
    let has_signer = auth_store::is_authenticated() && *nostr_client::HAS_SIGNER.read();

    let publisher_profile = profiles::get_profile_tracked(&order.pubkey);
    let publisher_name = publisher_profile
        .as_ref()
        .and_then(|p| p.display_name.clone().or_else(|| p.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .or_else(|| order.instance_name.clone())
        .or_else(|| mostro::find_by_pubkey(&order.pubkey).map(|c| c.region.to_string()))
        .unwrap_or_else(|| truncate_pubkey(&order.pubkey));
    let publisher_pic = publisher_profile.and_then(|p| p.picture);
    let is_active_daemon = mostro::try_get_node_config()
        .is_some_and(|c| c.pubkey.eq_ignore_ascii_case(&order.pubkey));

    let recover_oid = order.order_id.clone();
    let owned_oid = order.order_id.clone();
    let nav_for_recover = nav;

    rsx! {
        div { class: "max-w-3xl mx-auto px-4 py-5 space-y-4",
            NoteFollowReportBanner { event_id: order.event_id.clone() }
            // Directional Taker Summary Banner
            div {
                class: if is_taker_buying_btc {
                    "rounded-2xl border border-emerald-500/30 bg-emerald-500/8 p-4 flex items-center justify-between gap-3 flex-wrap"
                } else {
                    "rounded-2xl border border-amber-500/30 bg-amber-500/8 p-4 flex items-center justify-between gap-3 flex-wrap"
                },
                div { class: "flex items-center gap-2.5 min-w-0",
                    div {
                        class: if is_taker_buying_btc {
                            "w-9 h-9 rounded-xl bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 flex items-center justify-center shrink-0"
                        } else {
                            "w-9 h-9 rounded-xl bg-amber-500/15 text-amber-700 dark:text-amber-300 flex items-center justify-center shrink-0"
                        },
                        ArrowsExchangeIcon { class: "w-4.5 h-4.5".to_string() }
                    }
                    div { class: "min-w-0",
                        p { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                            if is_taker_buying_btc {
                                "Take to Buy BTC · Maker sells BTC"
                            } else {
                                "Take to Sell BTC · Maker buys BTC"
                            }
                        }
                        p { class: "text-sm font-semibold text-foreground tabular-nums",
                            if is_taker_buying_btc {
                                "You pay {amount_display} → You receive {sats_display}"
                            } else {
                                "You lock {sats_display} → You receive {amount_display}"
                            }
                        }
                    }
                }
                P2PStatusBadge { status: order.status }
            }

            // Primary Order Details Card
            section { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                div { class: "flex items-start justify-between gap-3 flex-wrap",
                    div { class: "space-y-1",
                        div { class: "flex items-center gap-2 flex-wrap",
                            P2PTypeBadge { order_type: order.order_type }
                            if is_xsl {
                                span { class: "px-2 py-0.5 text-xs font-semibold rounded-full bg-teal-500/15 text-teal-700 dark:text-teal-300 border border-teal-500/30",
                                    "Scruple XSL"
                                }
                            }
                            if let Some(ref inst) = order.instance_name {
                                span { class: "px-2 py-0.5 text-xs font-medium rounded-full bg-muted text-muted-foreground",
                                    "{inst}"
                                }
                            }
                        }
                        div { class: "text-2xl sm:text-3xl font-bold tracking-tight tabular-nums text-foreground",
                            "{amount_display}"
                        }
                    }
                    div { class: "text-right space-y-1 tabular-nums",
                        div { class: "inline-flex items-center gap-1.5 text-sm font-semibold text-foreground",
                            BitcoinIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                            "{sats_display}"
                        }
                        if let Some(spx) = implied_sats_per_xsl {
                            p { class: "text-xs font-semibold text-teal-700 dark:text-teal-300",
                                "{spx} sats / XSL"
                            }
                        } else if let Some(ref prem) = premium_display {
                            p {
                                class: if order.premium.unwrap_or(0.0) > 0.0 {
                                    "text-xs font-semibold text-amber-600 dark:text-amber-400"
                                } else if order.premium.unwrap_or(0.0) < 0.0 {
                                    "text-xs font-semibold text-emerald-600 dark:text-emerald-400"
                                } else {
                                    "text-xs font-medium text-muted-foreground"
                                },
                                "{prem} vs market"
                            }
                        }
                    }
                }

                // Payment Methods
                div { class: "pt-3 border-t border-border/60 space-y-2",
                    p { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                        "Payment Methods"
                    }
                    div { class: "flex flex-wrap gap-1.5",
                        for method in order.payment_methods.iter() {
                            span {
                                key: "{method}",
                                class: "px-2.5 py-1 rounded-xl bg-muted text-xs font-medium text-foreground",
                                "{method}"
                            }
                        }
                    }
                }

                // Settlement Layer, Network, Bond, Expiry
                div { class: "grid grid-cols-2 sm:grid-cols-3 gap-3 pt-3 border-t border-border/60 text-xs",
                    div { class: "space-y-1",
                        p { class: "text-muted-foreground", "Settlement Layer" }
                        P2PLayerBadge { layer: order.layer }
                    }
                    div { class: "space-y-1",
                        p { class: "text-muted-foreground", "Network" }
                        P2PNetworkBadge { network: order.network }
                    }
                    if let Some(bond) = order.bond {
                        div { class: "space-y-1",
                            p { class: "text-muted-foreground", "Anti-Abuse Bond" }
                            p { class: "font-semibold text-foreground tabular-nums", "{bond}% collateral" }
                        }
                    }
                    if let Some(exp) = order.expires_at {
                        div { class: "space-y-1",
                            p { class: "text-muted-foreground", "Expiration" }
                            for _ in std::iter::once(()) {
                                OrderExpiryCountdown { key: "{exp}", expires_at: exp }
                            }
                        }
                    }
                    if let Some(ref rating) = order.rating {
                        if rating.total_reviews > 0 {
                            div { class: "space-y-1",
                                p { class: "text-muted-foreground", "Maker Reputation" }
                                div { class: "inline-flex items-center gap-1 font-semibold text-foreground tabular-nums",
                                    StarFilledIcon { class: "w-3.5 h-3.5 text-amber-500 shrink-0".to_string() }
                                    "{rating.average():.1}"
                                    span { class: "font-normal text-muted-foreground",
                                        "({rating.total_reviews})"
                                    }
                                    if rating.days > 0 {
                                        span { class: "font-normal text-muted-foreground",
                                            "· {rating.days}d"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    if let Some(ref maker_name) = order.maker_name {
                        div { class: "space-y-1",
                            p { class: "text-muted-foreground", "Maker" }
                            p { class: "font-medium text-foreground truncate", "{maker_name}" }
                        }
                    }
                }

                if let Some(ref mint_url) = order.cashu_mint_url {
                    div { class: "pt-3 border-t border-border/60 flex items-center gap-2 text-xs",
                        WalletIcon { class: "w-4 h-4 text-purple-500 shrink-0".to_string() }
                        span { class: "text-muted-foreground shrink-0", "Cashu Escrow Mint:" }
                        code { class: "font-mono text-foreground truncate", "{mint_url}" }
                    }
                }

                if let Some(g) = order
                    .geohash
                    .as_deref()
                    .filter(|g| nostrblue_protocol::places::Bounds::decode(g).is_some())
                {
                    div { class: "pt-3 border-t border-border/60 flex items-center justify-between gap-2 flex-wrap",
                        div { class: "inline-flex items-center gap-1.5 text-xs text-muted-foreground",
                            MapPinIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                            span { "Face-to-Face Area (Geohash):" }
                            code { class: "font-mono font-semibold text-foreground", "{g}" }
                        }
                        Link {
                            to: crate::route_paths::maps_with_query(&(MapQuery::geohash(g).with_label("F2F Trade Area"))),
                            class: "inline-flex items-center gap-1 text-xs font-semibold text-primary hover:underline",
                            span { "Open on Maps" }
                            ArrowRightLineIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }
            }

            // Ownership / Active Trade Banner
            if is_mostro && is_owned {
                div { class: "rounded-2xl bg-primary/10 border border-primary/30 p-4 flex items-center justify-between gap-3 flex-wrap",
                    div { class: "flex items-center gap-2 text-sm font-semibold text-primary",
                        CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span {
                            if is_maker { "You created this order" } else { "You have a trade on this order" }
                        }
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 text-xs font-semibold bg-primary text-primary-foreground rounded-xl hover:bg-primary/90 transition cursor-pointer",
                        onclick: move |_| {
                            let _ = nav.push(crate::route_paths::mostro_trade_detail(&(owned_oid.clone())));
                        },
                        span { "Open Trade" }
                        ArrowRightLineIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }

            // Primary Take Action Card
            if is_mostro && is_pending && !is_owned {
                section { class: "rounded-2xl border border-border bg-card p-5 flex items-center justify-between gap-4 flex-wrap",
                    div { class: "space-y-0.5",
                        h3 { class: "text-sm font-semibold text-foreground",
                            {i18n::tr("mostro.take_with_mostro")}
                        }
                        p { class: "text-xs text-muted-foreground",
                            if has_signer {
                                "Review exact fees, bond rules, and payout method before committing to escrow."
                            } else {
                                "Sign in with a signer to trade via Mostro escrow."
                            }
                        }
                    }
                    TakeMostroButton { order: order.clone() }
                }
            } else if is_mostro && !is_pending {
                div { class: "rounded-2xl bg-muted/40 border border-border p-4 flex items-center gap-2 text-xs text-muted-foreground",
                    AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span { "This order is no longer open for taking." }
                }
            } else if !is_mostro {
                section { class: "rounded-2xl border border-border bg-card p-4 space-y-2.5",
                    p { class: "text-xs text-muted-foreground",
                        "Published via external NIP-69 platform"
                        if let Some(ref plat) = order.platform {
                            " ({plat})"
                        }
                        ". Direct escrow execution in nostr.blue requires a Mostro daemon."
                    }
                    if let Some(ref source) = order.source {
                        if let Some(href) = crate::utils::validation::safe_external_href(source) {
                            a {
                                href: "{href}",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                class: "inline-flex items-center gap-1.5 text-xs font-semibold text-primary hover:underline",
                                span { "Open on external platform" }
                                ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                            }
                        }
                    }
                }
            }

            // Coordinator / Publisher Identity Card + Web of Trust
            section { class: "rounded-2xl border border-border bg-card p-4 flex items-center justify-between gap-3 flex-wrap",
                div { class: "flex items-center gap-3 min-w-0",
                    UserAvatar {
                        picture: publisher_pic,
                        name: publisher_name.clone(),
                        class: "w-10 h-10 rounded-xl shrink-0".to_string(),
                        author_pubkey: Some(order.pubkey.clone()),
                    }
                    div { class: "min-w-0 space-y-0.5",
                        p { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                            if is_mostro { "Mostro Daemon · Publisher Trust" } else { "Order Publisher · Trust" }
                        }
                        div { class: "flex items-center gap-2 flex-wrap",
                            span { class: "text-sm font-semibold text-foreground truncate", "{publisher_name}" }
                            ProfileTrustBadge {
                                pubkey_hex: order.pubkey.clone(),
                                is_own_profile: false,
                                on_open_sheet: move |_| trust_sheet_open.set(true),
                            }
                        }
                    }
                }
                div { class: "flex items-center gap-2 shrink-0",
                    if is_active_daemon {
                        Link {
                            to: crate::route_paths::mostro_node_info(),
                            class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-xl border border-border text-xs font-medium hover:bg-accent transition",
                            ShieldIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                            "Node Info"
                        }
                    }
                    Link {
                        to: crate::route_paths::profile(&(crate::utils::nips::nip19_urls::profile_route_id(&order.pubkey))),
                        class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-xl border border-border text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition",
                        "Profile"
                    }
                    if auth_store::is_authenticated() && !is_owned {
                        button {
                            r#type: "button",
                            class: "p-1.5 rounded-xl border border-border text-muted-foreground hover:text-destructive hover:border-destructive/40 transition cursor-pointer",
                            title: "Report suspicious order or daemon publisher (NIP-56)",
                            aria_label: "Report order publisher",
                            onclick: move |_| report_open.set(true),
                            FlagIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }
            }

            // Order Recovery Affordance (Mostro only)
            if is_mostro && !is_owned {
                div { class: "rounded-2xl bg-muted/25 border border-dashed border-border p-4 flex items-center justify-between gap-3 flex-wrap",
                    p { class: "text-xs text-muted-foreground",
                        "Is this your order, but missing from My Trades after a restore or device switch?"
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium border border-border rounded-xl bg-background hover:bg-accent transition cursor-pointer disabled:opacity-50 shrink-0",
                        disabled: *recovering.read() || mostro::is_restore_in_progress(),
                        onclick: {
                            let order_daemon_pk = order.pubkey.clone();
                            let order_source_tag = order.source.clone();
                            move |_| {
                            let oid = recover_oid.clone();
                            let nav_inner = nav_for_recover;
                            let order_daemon_pk = order_daemon_pk.clone();
                            let order_source_tag = order_source_tag.clone();
                            spawn(async move {
                                let uuid = match uuid::Uuid::parse_str(&oid) {
                                    Ok(u) => u,
                                    Err(_) => {
                                        toast.error(
                                            "Cannot recover".to_string(),
                                            ToastOptions::new()
                                                .description("Order id is not a valid UUID.")
                                                .duration(Duration::from_secs(4)),
                                        );
                                        return;
                                    }
                                };
                                // Resolve the order's OWN hosting daemon (`M4`) so recovery works
                                // even when browsing a non-active daemon's order.
                                let target_daemon_cfg = {
                                    use crate::stores::entity_store::EntityStoreExt;
                                    let parsed_src = order_source_tag
                                        .as_deref()
                                        .and_then(mostro::parse_source_tag);
                                    let hosting_pk = parsed_src
                                        .as_ref()
                                        .map(|s| s.mostro_pubkey.to_hex())
                                        .unwrap_or_else(|| order_daemon_pk.trim().to_ascii_lowercase());
                                    if !hosting_pk.is_empty() {
                                        if let Some(active) = mostro::try_get_node_config()
                                            && active.pubkey.eq_ignore_ascii_case(&hosting_pk)
                                        {
                                            Some(active)
                                        } else if let Some(known) =
                                            mostro::KNOWN_DAEMONS.resolve().peek_entry(&hosting_pk)
                                        {
                                            Some(known)
                                        } else if let Some(src) = parsed_src
                                            && !src.relays.is_empty()
                                        {
                                            let relays =
                                                crate::services::mostro_deeplink::filter_valid_deeplink_relays(
                                                    &src.relays,
                                                );
                                            if !relays.is_empty() {
                                                mostro::MostroNodeConfig::new(
                                                    hosting_pk.clone(),
                                                    relays,
                                                    None,
                                                )
                                                .ok()
                                            } else {
                                                None
                                            }
                                        } else if let Some(comm) =
                                            mostro::find_by_pubkey(&hosting_pk)
                                        {
                                            let relays: Vec<String> = comm
                                                .relays
                                                .iter()
                                                .map(|r| (*r).to_string())
                                                .collect();
                                            mostro::MostroNodeConfig::new(
                                                hosting_pk.clone(),
                                                relays,
                                                Some(comm.region.to_string()),
                                            )
                                            .ok()
                                        } else {
                                            None
                                        }
                                    } else {
                                        None
                                    }
                                };
                                recovering.set(true);
                                let res = match target_daemon_cfg {
                                    Some(ref cfg) => {
                                        mostro::restore::recover_order_by_id_on(uuid, cfg).await
                                    }
                                    None => mostro::recover_order_by_id(uuid).await,
                                };
                                match res {
                                    Ok(1) => {
                                        toast.success(
                                            "Order recovered".to_string(),
                                            ToastOptions::new()
                                                .description("Restored your trade record from the daemon.")
                                                .duration(Duration::from_secs(3)),
                                        );
                                        let _ = nav_inner.push(crate::route_paths::mostro_trade_detail(&(oid)));
                                    }
                                    Ok(_) => {
                                        toast.error(
                                            "Not found".to_string(),
                                            ToastOptions::new()
                                                .description("The daemon has no record of you owning this order.")
                                                .duration(Duration::from_secs(5)),
                                        );
                                    }
                                    Err(e) => {
                                        toast.error(
                                            "Recovery failed".to_string(),
                                            ToastOptions::new().description(e).duration(Duration::from_secs(6)),
                                        );
                                    }
                                }
                                recovering.set(false);
                            });
                        }},
                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                        if *recovering.read() { "Recovering…" } else { "Recover My Order" }
                    }
                }
            }

            p { class: "text-[11px] text-muted-foreground text-center pt-1",
                "Published {format_relative_time(Timestamp::from(order.created_at))}"
                if let Some(ref src) = order.source {
                    " · {src}"
                }
            }

            if *trust_sheet_open.read() {
                ProfileTrustSheet {
                    open: trust_sheet_open,
                    pubkey_hex: order.pubkey.clone(),
                    display_name: publisher_name,
                    ore_stats,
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
