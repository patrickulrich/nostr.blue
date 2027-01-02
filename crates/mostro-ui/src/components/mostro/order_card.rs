use crate::components::icons::{
    BitcoinIcon, CheckCircleIcon, ClockIcon, FlagIcon, MapPinIcon, StarFilledIcon,
};
use crate::components::mostro::TakeMostroButton;
use crate::components::{
    NoteFollowReportBanner, P2PLayerBadge, P2PStatusBadge, P2PTypeBadge, ReportModal, WotAuthorCue,
};
use crate::map_query::MapQuery;
use crate::services::btc_price;
use crate::stores::auth_store;
use crate::stores::mostro::i18n;
use crate::utils::duration::format_duration_compact;
use crate::utils::format::format_sats_with_unit;
use crate::utils::nip69::{OrderType, P2POrder};
use crate::utils::time::format_relative_time;
use dioxus::prelude::*;
use nostr::types::time::Timestamp;

/// P2P Order Card for list/mobile display
#[component]
pub fn P2POrderCard(
    order: P2POrder,
    #[props(default = false)] show_network_meta: bool,
) -> Element {
    let mut report_open = use_signal(|| false);
    crate::components::mostro::use_mostro_back_dismiss(
        *report_open.read(),
        use_callback(move |()| report_open.set(false)),
    );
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
    let (premium_display, premium_class) = order
        .premium
        .map(|p| {
            if p > 0.0 {
                (
                    format!("+{p:.1}%"),
                    "text-amber-600 dark:text-amber-400",
                )
            } else if p < 0.0 {
                (
                    format!("{p:.1}%"),
                    "text-emerald-600 dark:text-emerald-400",
                )
            } else {
                ("0.0%".to_string(), "text-muted-foreground")
            }
        })
        .map(|(display, class)| (Some(display), class))
        .unwrap_or((None, ""));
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
    let payment_methods_display: Vec<&str> = order
        .payment_methods
        .iter()
        .take(3)
        .map(|s| s.as_str())
        .collect();
    let extra_methods = order.payment_methods.len().saturating_sub(3);
    let is_expired = order.expires_at.is_some() && order.time_remaining().is_none();
    let is_mine = !crate::stores::mostro::creation_ledger::entries_for_order(&order.order_id)
        .is_empty();
    let is_taker_buying = order.order_type == OrderType::Sell;
    let is_range_order = matches!(order.fiat_amount, crate::utils::nip69::FiatAmount::Range { .. });
    let valid_geohash = order
        .geohash
        .as_deref()
        .filter(|g| nostrblue_protocol::places::Bounds::decode(g).is_some())
        .map(str::to_string);

    rsx! {
        div { class: "rounded-2xl border border-border bg-card hover:border-primary/40 transition p-4 space-y-2.5",
            if show_network_meta {
                NoteFollowReportBanner { event_id: order.event_id.clone() }
            }
            Link {
                to: crate::route_paths::mostro_order_detail(&(order.naddr.clone())),
                class: "block space-y-2",
                div { class: "flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-1.5 flex-wrap",
                        P2PTypeBadge { order_type: order.order_type }
                        if is_range_order {
                            span { class: "px-2 py-0.5 text-[11px] font-medium bg-muted text-muted-foreground rounded-full",
                                "Range"
                            }
                        }
                        if is_mine {
                            span { class: "inline-flex items-center gap-1 px-2 py-0.5 text-[11px] font-semibold bg-primary/15 text-primary rounded-full",
                                CheckCircleIcon { class: "w-3 h-3".to_string() }
                                "Yours"
                            }
                        }
                        if show_network_meta {
                            span {
                                title: "Daemon / Publisher Web of Trust",
                                WotAuthorCue { author_pubkey: order.pubkey.clone() }
                            }
                        }
                    }
                    span { class: "text-lg font-bold tabular-nums text-foreground", "{amount_display}" }
                }

                // Taker-first polarity caption clarifying maker side + directional flow
                p { class: "text-xs text-muted-foreground tabular-nums",
                    if is_taker_buying {
                        "Maker sells BTC · You pay {amount_display} → receive {sats_display}"
                    } else {
                        "Maker buys BTC · You lock {sats_display} → receive {amount_display}"
                    }
                }

                div { class: "flex items-center gap-3 text-xs text-muted-foreground tabular-nums flex-wrap",
                    span { class: "inline-flex items-center gap-1 font-medium text-foreground",
                        BitcoinIcon { class: "w-3.5 h-3.5 text-amber-500 shrink-0".to_string() }
                        "{sats_display}"
                    }
                    if let Some(spx) = implied_sats_per_xsl {
                        span { class: "px-2 py-0.5 text-[11px] font-semibold rounded-full bg-teal-500/15 text-teal-700 dark:text-teal-300",
                            "{spx} sats/XSL"
                        }
                    } else if let Some(premium) = premium_display {
                        span { class: "{premium_class} font-semibold", "{premium}" }
                    }
                    if let Some(rating) = &order.rating {
                        if rating.total_reviews > 0 {
                            span { class: "inline-flex items-center gap-0.5 font-medium text-foreground",
                                StarFilledIcon { class: "w-3.5 h-3.5 text-amber-500 shrink-0".to_string() }
                                "{rating.average():.1}"
                                span { class: "text-muted-foreground font-normal", "({rating.total_reviews})" }
                            }
                            if rating.days > 0 {
                                span { class: "text-muted-foreground", "{rating.days}d" }
                            }
                        }
                    }
                }

                div { class: "flex flex-wrap gap-1.5",
                    for method in payment_methods_display {
                        span {
                            key: "{method}",
                            class: "px-2 py-0.5 text-xs bg-muted text-foreground/90 rounded-lg",
                            "{method}"
                        }
                    }
                    if extra_methods > 0 {
                        span { class: "px-2 py-0.5 text-xs text-muted-foreground", "+{extra_methods} more" }
                    }
                }

                div { class: "flex items-center justify-between gap-2 text-xs text-muted-foreground flex-wrap",
                    div { class: "flex items-center gap-1.5 flex-wrap",
                        P2PStatusBadge { status: order.status }
                        P2PLayerBadge { layer: order.layer }
                        if is_xsl {
                            span { class: "px-2 py-0.5 bg-teal-500/15 text-teal-700 dark:text-teal-300 rounded-full font-medium",
                                "Scruple"
                            }
                        }
                        if show_network_meta {
                            if let Some(ref inst) = order.instance_name {
                                span { class: "px-2 py-0.5 bg-accent text-foreground/85 rounded-full", "{inst}" }
                            } else if let Some(ref platform) = order.platform {
                                span { class: "px-2 py-0.5 bg-accent text-foreground/85 rounded-full", "{platform}" }
                            }
                        }
                    }
                    span { class: "tabular-nums", "{format_relative_time(Timestamp::from(order.created_at))}" }
                }

                if is_expired {
                    div { class: "text-xs text-destructive font-medium", {i18n::tr("mostro.expired")} }
                } else if let Some(remaining) = order.time_remaining() {
                    if remaining < 3600 {
                        div { class: "text-xs text-destructive inline-flex items-center gap-1 tabular-nums",
                            ClockIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                            "Expires in {format_duration_compact(remaining)}"
                        }
                    }
                }
            }

            // Sibling footer for interactive buttons & F2F Map link (never nests <button>/<a> inside <a>).
            div { class: "pt-2.5 border-t border-border/60 flex items-center justify-between gap-2 flex-wrap",
                div { class: "flex items-center gap-2",
                    if let Some(g) = valid_geohash {
                        Link {
                            to: crate::route_paths::maps_with_query(&(MapQuery::geohash(&g).with_label("F2F Trade Area"))),
                            class: "inline-flex items-center gap-1 px-2 py-1 rounded-lg bg-muted hover:bg-accent text-[11px] font-mono text-foreground transition",
                            MapPinIcon { class: "w-3 h-3 text-primary shrink-0".to_string() }
                            "F2F: {g}"
                        }
                    }
                    if show_network_meta && auth_store::is_authenticated() && !is_mine {
                        button {
                            r#type: "button",
                            class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                            title: "Report suspicious order or daemon publisher (NIP-56)",
                            aria_label: "Report order publisher",
                            onclick: move |_| report_open.set(true),
                            FlagIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }
                if order.platform.as_deref() == Some("mostro")
                    && order.status == crate::utils::nip69::OrderStatus::Pending
                    && !is_expired
                {
                    TakeMostroButton { order: order.clone() }
                } else {
                    Link {
                        to: crate::route_paths::mostro_order_detail(&(order.naddr.clone())),
                        class: "px-3 py-1.5 text-xs font-medium border border-border rounded-lg hover:bg-accent transition",
                        "View Details"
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

/// Geometry-matched skeleton loader for order cards
#[component]
pub fn P2POrderCardSkeleton() -> Element {
    rsx! {
        div { class: "rounded-2xl border border-border bg-card p-4 animate-pulse space-y-2.5",
            div { class: "flex items-center justify-between",
                div { class: "h-6 w-14 bg-muted rounded-md" }
                div { class: "h-6 w-24 bg-muted rounded-md" }
            }
            div { class: "h-3.5 w-52 bg-muted rounded" }
            div { class: "flex items-center gap-3",
                div { class: "h-4 w-24 bg-muted rounded" }
                div { class: "h-4 w-12 bg-muted rounded" }
            }
            div { class: "flex gap-1.5",
                div { class: "h-5 w-16 bg-muted rounded-lg" }
                div { class: "h-5 w-20 bg-muted rounded-lg" }
            }
            div { class: "pt-2.5 border-t border-border/60 flex items-center justify-between",
                div { class: "flex items-center gap-2",
                    div { class: "h-5 w-16 bg-muted rounded-full" }
                    div { class: "h-5 w-20 bg-muted rounded-full" }
                }
                div { class: "h-7 w-20 bg-muted rounded-lg" }
            }
        }
    }
}
