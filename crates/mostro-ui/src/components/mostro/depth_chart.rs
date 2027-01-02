//! Single-Currency Taker-Aligned P2P Depth Chart Component
//!
//! Native SVG step-function depth chart scoped to ONE currency at a time
//! (never mixing USD/EUR/ARS/XSL), with taker-aligned polarity colors:
//! - **Buy BTC** (maker `Sell` orders, taker buys BTC): Emerald (`rgb(16, 185, 129)`)
//! - **Sell BTC** (maker `Buy` orders, taker sells BTC): Amber (`rgb(245, 158, 11)`)
//!
//! Also derives implied premium for fixed-sats orders (`amount_sats > 0`) against
//! the live BTC spot rate and auto-scales the X-axis around observed order spreads.

use nostrblue_protocol::CompactSortExt;
use crate::utils::format::format_sats_with_unit;
use crate::utils::nip69::{FiatAmount, OrderType, P2POrder};
use dioxus::prelude::*;
use std::collections::HashMap;

#[derive(Clone, Debug)]
struct DepthData {
    /// Taker Buy BTC (maker Sell) sorted by premium ascending (cheapest BTC first).
    taker_buy_btc: Vec<(f64, u64)>,
    /// Taker Sell BTC (maker Buy) sorted by premium descending (highest fiat return first).
    taker_sell_btc: Vec<(f64, u64)>,
    max_cumulative: u64,
    min_premium: f64,
    max_premium: f64,
}

impl DepthData {
    fn new() -> Self {
        Self {
            taker_buy_btc: Vec::new(),
            taker_sell_btc: Vec::new(),
            max_cumulative: 0,
            min_premium: -5.0,
            max_premium: 10.0,
        }
    }
}

/// Extract an order's effective premium percentage: uses explicit `order.premium`
/// when present, or infers implied premium for fixed-sats orders (`amount_sats > 0`)
/// against the live BTC spot price for `order.currency`.
fn effective_order_premium(order: &P2POrder) -> Option<f64> {
    if let Some(p) = order.premium
        && p.is_finite()
    {
        return Some(p);
    }
    if order.amount_sats == 0 {
        return None;
    }
    let fiat = match order.fiat_amount {
        FiatAmount::Fixed(v) if v > 0.0 => v,
        FiatAmount::Range { min, max } if min > 0.0 && max >= min => (min + max) / 2.0,
        _ => return None,
    };
    let spot = crate::services::btc_price::get_btc_price(&order.currency)?;
    if !spot.is_finite() || spot <= 0.0 {
        return None;
    }
    // Since `sats = (fiat / spot) * 1e8 * (1 - prem / 100)`,
    // `prem = (1 - (sats / 1e8) * (spot / fiat)) * 100`.
    let btc = order.amount_sats as f64 / 100_000_000.0;
    let implied = (1.0 - (btc * spot / fiat)) * 100.0;
    if implied.is_finite() && (-50.0..=50.0).contains(&implied) {
        Some(implied)
    } else {
        None
    }
}

fn order_sats_estimate(order: &P2POrder) -> Option<u64> {
    if order.amount_sats > 0 {
        Some(order.amount_sats)
    } else {
        let rate = crate::services::btc_price::get_btc_price(&order.currency)?;
        let sats = order.calc_sats_at_rate(rate);
        (sats > 0).then_some(sats)
    }
}

/// Rank currencies present in active orders by cumulative estimated sats (most liquid first).
fn ranked_currencies(orders: &[P2POrder]) -> Vec<(String, usize)> {
    let mut stats: HashMap<String, (usize, u64)> = HashMap::new();
    for o in orders.iter().filter(|o| o.is_active()) {
        let code = o.currency.trim().to_ascii_uppercase();
        if code.is_empty() {
            continue;
        }
        let sats = order_sats_estimate(o).unwrap_or(1);
        stats
            .entry(code)
            .and_modify(|(cnt, vol)| {
                *cnt += 1;
                *vol = vol.saturating_add(sats);
            })
            .or_insert((1, sats));
    }
    let mut ranked: Vec<(String, usize, u64)> = stats
        .into_iter()
        .map(|(code, (cnt, vol))| (code, cnt, vol))
        .collect();
    ranked.sort_compact_by(|a, b| b.2.cmp(&a.2).then_with(|| b.1.cmp(&a.1)).then_with(|| a.0.cmp(&b.0)));
    ranked.into_iter().map(|(c, cnt, _)| (c, cnt)).collect()
}

fn compute_depth_data(orders: &[P2POrder], currency: &str) -> DepthData {
    let mut data = DepthData::new();
    let mut buy_btc_points: Vec<(f64, u64)> = Vec::new();
    let mut sell_btc_points: Vec<(f64, u64)> = Vec::new();

    for order in orders
        .iter()
        .filter(|o| o.is_active() && o.currency.eq_ignore_ascii_case(currency))
    {
        let Some(prem) = effective_order_premium(order) else {
            continue;
        };
        let Some(sats) = order_sats_estimate(order) else {
            continue;
        };
        match order.order_type {
            // Maker Sell = Taker Buy BTC
            OrderType::Sell => buy_btc_points.push((prem, sats)),
            // Maker Buy = Taker Sell BTC
            OrderType::Buy => sell_btc_points.push((prem, sats)),
        }
    }

    if buy_btc_points.is_empty() && sell_btc_points.is_empty() {
        return data;
    }

    buy_btc_points.sort_compact_by(|a, b| a.0.total_cmp(&b.0));
    sell_btc_points.sort_compact_by(|a, b| b.0.total_cmp(&a.0));

    let mut min_p = 0.0_f64;
    let mut max_p = 0.0_f64;
    let mut cumulative: u64 = 0;
    for (prem, sats) in buy_btc_points {
        min_p = min_p.min(prem);
        max_p = max_p.max(prem);
        cumulative = cumulative.saturating_add(sats);
        data.taker_buy_btc.push((prem, cumulative));
    }
    data.max_cumulative = data.max_cumulative.max(cumulative);

    cumulative = 0;
    for (prem, sats) in sell_btc_points {
        min_p = min_p.min(prem);
        max_p = max_p.max(prem);
        cumulative = cumulative.saturating_add(sats);
        data.taker_sell_btc.push((prem, cumulative));
    }
    data.max_cumulative = data.max_cumulative.max(cumulative);
    if data.max_cumulative == 0 {
        data.max_cumulative = 1;
    }

    // Auto-scale X-axis bounds to nice 5% steps with comfortable breathing room.
    let snapped_min = (((min_p - 1.5) / 5.0).floor() * 5.0).clamp(-30.0, -5.0);
    let snapped_max = (((max_p + 1.5) / 5.0).ceil() * 5.0).clamp(5.0, 35.0);
    data.min_premium = snapped_min;
    data.max_premium = if snapped_max <= snapped_min {
        snapped_min + 10.0
    } else {
        snapped_max
    };
    data
}

struct ChartMargins {
    top: f64,
    right: f64,
    bottom: f64,
    left: f64,
}

fn premium_to_x(
    premium: f64,
    min_premium: f64,
    max_premium: f64,
    width: f64,
    margins: &ChartMargins,
) -> f64 {
    let clamped = premium.clamp(min_premium, max_premium);
    let plot_w = width - margins.left - margins.right;
    let span = (max_premium - min_premium).max(1.0);
    margins.left + (clamped - min_premium) / span * plot_w
}

fn sats_to_y(sats: u64, max_sats: u64, height: f64, margins: &ChartMargins) -> f64 {
    let baseline = height - margins.bottom;
    let plot_h = height - margins.top - margins.bottom;
    baseline - (sats as f64 / max_sats.max(1) as f64) * plot_h
}

fn build_area_path(
    data: &[(f64, u64)],
    depth_data: &DepthData,
    width: f64,
    height: f64,
    margins: &ChartMargins,
    extend_to_premium: f64,
) -> String {
    if data.is_empty() {
        return String::new();
    }
    use std::fmt::Write;
    let min_premium = depth_data.min_premium;
    let max_premium = depth_data.max_premium;
    let max_sats = depth_data.max_cumulative;
    let baseline = height - margins.bottom;
    let first_x = premium_to_x(data[0].0, min_premium, max_premium, width, margins);
    let mut prev_y = sats_to_y(data[0].1, max_sats, height, margins);
    let mut path = String::new();
    let _ = write!(path, "M {first_x} {baseline} L {first_x} {prev_y}");
    for (premium, cumulative) in data.iter().skip(1) {
        let x = premium_to_x(*premium, min_premium, max_premium, width, margins);
        let y = sats_to_y(*cumulative, max_sats, height, margins);
        let _ = write!(path, " L {x} {prev_y} L {x} {y}");
        prev_y = y;
    }
    // Extend the cumulative plateau cleanly to the outer chart edge so single-order
    // books still render a full horizontal step rather than a 0-width vertical line (`M19`).
    let edge_x = premium_to_x(extend_to_premium, min_premium, max_premium, width, margins);
    let _ = write!(path, " L {edge_x} {prev_y} L {edge_x} {baseline} Z");
    path
}

#[component]
pub fn P2PDepthChart(
    orders: Vec<P2POrder>,
    /// Active currency filter from the Order Book (`None` = auto-pick most liquid currency).
    #[props(default)]
    selected_currency: Option<String>,
) -> Element {
    let mut local_currency = use_signal(|| Option::<String>::None);
    let currencies = ranked_currencies(&orders);

    let effective_currency: Option<String> = selected_currency
        .as_deref()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            local_currency
                .read()
                .as_ref()
                .filter(|c| currencies.iter().any(|(code, _)| code.eq_ignore_ascii_case(c)))
                .cloned()
        })
        .or_else(|| currencies.first().map(|(c, _)| c.clone()));

    let width = 800.0_f64;
    let height = 380.0_f64;
    let margins = ChartMargins {
        top: 30.0,
        right: 28.0,
        bottom: 48.0,
        left: 76.0,
    };

    let depth_data = effective_currency
        .as_deref()
        .map(|cur| compute_depth_data(&orders, cur))
        .unwrap_or_else(DepthData::new);
    let has_data = !depth_data.taker_buy_btc.is_empty() || !depth_data.taker_sell_btc.is_empty();

    let buy_btc_path = build_area_path(
        &depth_data.taker_buy_btc,
        &depth_data,
        width,
        height,
        &margins,
        depth_data.max_premium,
    );
    let sell_btc_path = build_area_path(
        &depth_data.taker_sell_btc,
        &depth_data,
        width,
        height,
        &margins,
        depth_data.min_premium,
    );

    let y_ticks: Vec<u64> = (0..=4)
        .map(|i| (depth_data.max_cumulative as f64 * i as f64 / 4.0).round() as u64)
        .collect();
    let x_ticks: Vec<i32> = {
        let lo = depth_data.min_premium as i32;
        let hi = depth_data.max_premium as i32;
        let step = if hi - lo > 35 { 10 } else { 5 };
        let mut ticks = Vec::new();
        let mut v = lo;
        while v <= hi {
            ticks.push(v);
            v += step;
        }
        if !ticks.contains(&0) && lo < 0 && hi > 0 {
            ticks.push(0);
            ticks.sort_unstable();
        }
        ticks
    };

    let buy_btc_count = depth_data.taker_buy_btc.len();
    let sell_btc_count = depth_data.taker_sell_btc.len();
    let buy_btc_total = depth_data.taker_buy_btc.last().map(|(_, s)| *s).unwrap_or(0);
    let sell_btc_total = depth_data.taker_sell_btc.last().map(|(_, s)| *s).unwrap_or(0);
    let cur_label = effective_currency.as_deref().unwrap_or("—");
    let chart_summary = format!(
        "{cur_label} order book depth: {buy_btc_count} Buy BTC offers totaling {} and {sell_btc_count} Sell BTC offers totaling {}",
        format_sats_with_unit(buy_btc_total),
        format_sats_with_unit(sell_btc_total)
    );

    rsx! {
        div { class: "w-full bg-card border border-border rounded-2xl p-4 space-y-3",
            div { class: "flex items-center justify-between gap-2 flex-wrap",
                div { class: "flex items-center gap-2 flex-wrap",
                    h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                        "Market Depth ({cur_label})"
                    }
                    if selected_currency.is_none() && currencies.len() > 1 {
                        div { class: "flex items-center gap-1 flex-wrap",
                            for (code, cnt) in currencies.iter().take(6) {
                                {
                                    let is_sel = effective_currency
                                        .as_deref()
                                        .is_some_and(|c| c.eq_ignore_ascii_case(code));
                                    let code_click = code.clone();
                                    rsx! {
                                        button {
                                            key: "dcur-{code}",
                                            r#type: "button",
                                            class: if is_sel {
                                                "px-2 py-0.5 rounded-full text-[11px] font-semibold bg-primary text-primary-foreground cursor-pointer"
                                            } else {
                                                "px-2 py-0.5 rounded-full text-[11px] font-medium bg-muted text-muted-foreground hover:text-foreground cursor-pointer"
                                            },
                                            onclick: move |_| local_currency.set(Some(code_click.clone())),
                                            "{code} ({cnt})"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                div { class: "flex items-center gap-3 text-[11px] tabular-nums",
                    span { class: "inline-flex items-center gap-1.5 text-emerald-700 dark:text-emerald-300 font-medium",
                        span { class: "w-2.5 h-2.5 rounded-sm bg-emerald-500 inline-block" }
                        "Buy BTC ({buy_btc_count})"
                    }
                    span { class: "inline-flex items-center gap-1.5 text-amber-700 dark:text-amber-300 font-medium",
                        span { class: "w-2.5 h-2.5 rounded-sm bg-amber-500 inline-block" }
                        "Sell BTC ({sell_btc_count})"
                    }
                }
            }

            div {
                class: "w-full",
                style: "aspect-ratio: 2.1/1; min-height: 190px;",
                if !has_data {
                    div { class: "w-full h-full flex items-center justify-center text-xs text-muted-foreground",
                        "No priced orders in {cur_label} to chart yet"
                    }
                } else {
                    svg {
                        role: "img",
                        "aria-label": "{chart_summary}",
                        view_box: "0 0 {width} {height}",
                        preserve_aspect_ratio: "xMidYMid meet",
                        class: "w-full h-full",
                        title { "{chart_summary}" }
                        rect {
                            x: "0",
                            y: "0",
                            width: "{width}",
                            height: "{height}",
                            fill: "transparent",
                        }
                        g { class: "grid-lines",
                            for i in 0..5 {
                                {
                                    let plot_h = height - margins.top - margins.bottom;
                                    let y = margins.top + (i as f64) * plot_h / 4.0;
                                    rsx! {
                                        line {
                                            x1: "{margins.left}",
                                            y1: "{y}",
                                            x2: "{width - margins.right}",
                                            y2: "{y}",
                                            stroke: "currentColor",
                                            stroke_opacity: "0.1",
                                            stroke_width: "1",
                                        }
                                    }
                                }
                            }
                        }
                        g { class: "grid-lines-vertical",
                            for premium in x_ticks.iter() {
                                {
                                    let x = premium_to_x(
                                        *premium as f64,
                                        depth_data.min_premium,
                                        depth_data.max_premium,
                                        width,
                                        &margins,
                                    );
                                    rsx! {
                                        line {
                                            x1: "{x}",
                                            y1: "{margins.top}",
                                            x2: "{x}",
                                            y2: "{height - margins.bottom}",
                                            stroke: "currentColor",
                                            stroke_opacity: "0.06",
                                            stroke_width: "1",
                                        }
                                    }
                                }
                            }
                        }
                        {
                            let zero_x = premium_to_x(
                                0.0,
                                depth_data.min_premium,
                                depth_data.max_premium,
                                width,
                                &margins,
                            );
                            rsx! {
                                line {
                                    x1: "{zero_x}",
                                    y1: "{margins.top}",
                                    x2: "{zero_x}",
                                    y2: "{height - margins.bottom}",
                                    stroke: "currentColor",
                                    stroke_opacity: "0.35",
                                    stroke_width: "1",
                                    stroke_dasharray: "4,4",
                                }
                            }
                        }
                        // Taker Buy BTC (Maker Sell) — Emerald
                        if !buy_btc_path.is_empty() {
                            path {
                                d: "{buy_btc_path}",
                                fill: "rgba(16, 185, 129, 0.22)",
                                stroke: "rgb(16, 185, 129)",
                                stroke_width: "2",
                                stroke_linecap: "round",
                                stroke_linejoin: "miter",
                            }
                        }
                        // Taker Sell BTC (Maker Buy) — Amber
                        if !sell_btc_path.is_empty() {
                            path {
                                d: "{sell_btc_path}",
                                fill: "rgba(245, 158, 11, 0.22)",
                                stroke: "rgb(245, 158, 11)",
                                stroke_width: "2",
                                stroke_linecap: "round",
                                stroke_linejoin: "miter",
                            }
                        }
                        g { class: "x-axis-labels",
                            for premium in x_ticks.iter() {
                                {
                                    let x = premium_to_x(
                                        *premium as f64,
                                        depth_data.min_premium,
                                        depth_data.max_premium,
                                        width,
                                        &margins,
                                    );
                                    let label = if *premium > 0 {
                                        format!("+{premium}%")
                                    } else {
                                        format!("{premium}%")
                                    };
                                    rsx! {
                                        text {
                                            x: "{x}",
                                            y: "{height - 18.0}",
                                            text_anchor: "middle",
                                            font_size: "11",
                                            fill: "currentColor",
                                            fill_opacity: "0.65",
                                            "{label}"
                                        }
                                    }
                                }
                            }
                        }
                        text {
                            x: "{(margins.left + width - margins.right) / 2.0}",
                            y: "{height - 2.0}",
                            text_anchor: "middle",
                            font_size: "11",
                            fill: "currentColor",
                            fill_opacity: "0.6",
                            "Premium vs Spot ({cur_label})"
                        }
                        g { class: "y-axis-labels",
                            for (i, sats) in y_ticks.iter().enumerate() {
                                {
                                    let plot_h = height - margins.top - margins.bottom;
                                    let y = height - margins.bottom - (i as f64) * plot_h / 4.0;
                                    let label = format_sats_with_unit(*sats);
                                    rsx! {
                                        text {
                                            x: "{margins.left - 8.0}",
                                            y: "{y + 4.0}",
                                            text_anchor: "end",
                                            font_size: "10",
                                            fill: "currentColor",
                                            fill_opacity: "0.65",
                                            "{label}"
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

/// Skeleton loader for depth chart
#[component]
pub fn P2PDepthChartSkeleton() -> Element {
    rsx! {
        div {
            class: "w-full bg-card border border-border rounded-2xl p-4 animate-pulse",
            style: "aspect-ratio: 2.1/1; min-height: 190px;",
            div { class: "w-full h-full flex items-center justify-center",
                div { class: "h-32 w-3/4 bg-muted rounded-xl" }
            }
        }
    }
}
