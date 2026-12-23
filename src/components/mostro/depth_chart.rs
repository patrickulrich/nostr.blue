//! P2P Depth Chart Component
//!
//! Native SVG step-function depth chart showing order liquidity distribution by premium percentage.
use crate::utils::format::format_sats_with_unit;
use crate::utils::nip69::{OrderType, P2POrder};
use dioxus::prelude::*;
/// Depth data for charting
#[derive(Clone, Debug)]
struct DepthData {
    /// Sell orders sorted by premium ascending (lowest premium = cheapest sats for buyer)
    sells: Vec<(f64, u64)>,
    /// Buy orders sorted by premium descending (highest premium = best return for taker)
    buys: Vec<(f64, u64)>,
    /// Maximum cumulative sats (for Y-axis scaling)
    max_cumulative: u64,
}
impl DepthData {
    fn new() -> Self {
        Self {
            sells: Vec::new(),
            buys: Vec::new(),
            max_cumulative: 0,
        }
    }
}
/// Compute depth data from orders
fn compute_depth_data(orders: &[P2POrder]) -> DepthData {
    let mut data = DepthData::new();
    let pending_orders: Vec<&P2POrder> = orders
        .iter()
        .filter(|o| {
            o.is_active()
                && o.premium
                    .map(|premium| premium.is_finite())
                    .unwrap_or(false)
        })
        .collect();
    if pending_orders.is_empty() {
        return data;
    }
    let mut sell_orders: Vec<&P2POrder> = pending_orders
        .iter()
        .filter(|o| o.order_type == OrderType::Sell)
        .copied()
        .collect();
    let mut buy_orders: Vec<&P2POrder> = pending_orders
        .iter()
        .filter(|o| o.order_type == OrderType::Buy)
        .copied()
        .collect();
    sell_orders.sort_by(|a, b| {
        a.premium
            .expect("finite premium filtered above")
            .partial_cmp(&b.premium.expect("finite premium filtered above"))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    buy_orders.sort_by(|a, b| {
        b.premium
            .expect("finite premium filtered above")
            .partial_cmp(&a.premium.expect("finite premium filtered above"))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let get_sats = |order: &P2POrder| -> Option<u64> {
        if order.amount_sats > 0 {
            Some(order.amount_sats)
        } else {
            let rate = crate::services::btc_price::get_btc_price(&order.currency)?;
            let sats = order.calc_sats_at_rate(rate);
            if sats > 0 { Some(sats) } else { None }
        }
    };
    let mut cumulative: u64 = 0;
    for order in &sell_orders {
        if let Some(sats) = get_sats(order) {
            cumulative = cumulative.saturating_add(sats);
            data.sells.push((
                order.premium.expect("finite premium filtered above"),
                cumulative,
            ));
        }
    }
    data.max_cumulative = data.max_cumulative.max(cumulative);
    cumulative = 0;
    for order in &buy_orders {
        if let Some(sats) = get_sats(order) {
            cumulative = cumulative.saturating_add(sats);
            data.buys.push((
                order.premium.expect("finite premium filtered above"),
                cumulative,
            ));
        }
    }
    data.max_cumulative = data.max_cumulative.max(cumulative);
    if data.max_cumulative == 0 {
        data.max_cumulative = 1;
    }
    data
}
struct ChartMargins {
    top: f64,
    right: f64,
    bottom: f64,
    left: f64,
}

/// Convert premium percentage to X coordinate
/// Clamps premiums outside the visible range to chart edges
fn premium_to_x(premium: f64, width: f64, margins: &ChartMargins) -> f64 {
    let min_premium = -10.0;
    let max_premium = 20.0;
    let clamped = premium.clamp(min_premium, max_premium);
    let plot_w = width - margins.left - margins.right;
    margins.left + (clamped - min_premium) / (max_premium - min_premium) * plot_w
}
/// Convert sats to Y coordinate
fn sats_to_y(sats: u64, max_sats: u64, height: f64, margins: &ChartMargins) -> f64 {
    let baseline = height - margins.bottom;
    let plot_h = height - margins.top - margins.bottom;
    baseline - (sats as f64 / max_sats as f64) * plot_h
}
/// Build SVG step-function path for cumulative order-book depth fill.
fn build_area_path(
    data: &[(f64, u64)],
    width: f64,
    height: f64,
    margins: &ChartMargins,
    max_sats: u64,
) -> String {
    if data.is_empty() {
        return String::new();
    }
    use std::fmt::Write;
    let baseline = height - margins.bottom;
    let first_x = premium_to_x(data[0].0, width, margins);
    let mut prev_y = sats_to_y(data[0].1, max_sats, height, margins);
    let mut path = String::new();
    write!(path, "M {} {}", first_x, baseline).unwrap();
    write!(path, " L {} {}", first_x, prev_y).unwrap();
    for (premium, cumulative) in data.iter().skip(1) {
        let x = premium_to_x(*premium, width, margins);
        let y = sats_to_y(*cumulative, max_sats, height, margins);
        // True step function: horizontal shelf at previous cumulative depth, then vertical jump.
        write!(path, " L {} {} L {} {}", x, prev_y, x, y).unwrap();
        prev_y = y;
    }
    let last_x = premium_to_x(data.last().unwrap().0, width, margins);
    write!(path, " L {} {} Z", last_x, baseline).unwrap();
    path
}
/// P2P Depth Chart component
#[component]
pub fn P2PDepthChart(orders: Vec<P2POrder>) -> Element {
    let width = 800.0_f64;
    let height = 400.0_f64;
    let margins = ChartMargins {
        top: 34.0,
        right: 28.0,
        bottom: 50.0,
        left: 72.0,
    };
    let depth_data = compute_depth_data(&orders);
    let has_data = !depth_data.sells.is_empty() || !depth_data.buys.is_empty();
    let sell_path = build_area_path(
        &depth_data.sells,
        width,
        height,
        &margins,
        depth_data.max_cumulative,
    );
    let buy_path = build_area_path(
        &depth_data.buys,
        width,
        height,
        &margins,
        depth_data.max_cumulative,
    );
    let y_ticks: Vec<u64> = if depth_data.max_cumulative > 0 {
        (0..=4)
            .map(|i| (depth_data.max_cumulative as f64 * i as f64 / 4.0) as u64)
            .collect()
    } else {
        vec![0]
    };
    let sell_count = depth_data.sells.len();
    let buy_count = depth_data.buys.len();
    let sell_total = depth_data.sells.last().map(|(_, s)| *s).unwrap_or(0);
    let buy_total = depth_data.buys.last().map(|(_, s)| *s).unwrap_or(0);
    let chart_summary = format!(
        "Order book depth chart: {buy_count} buy orders totaling {} and {sell_count} sell orders totaling {}",
        format_sats_with_unit(buy_total),
        format_sats_with_unit(sell_total)
    );
    rsx! {
        div { class: "w-full",
            div {
                class: "w-full bg-card border border-border rounded-2xl p-4",
                style: "aspect-ratio: 2/1; min-height: 200px;",
                if !has_data {
                    div { class: "w-full h-full flex items-center justify-center text-muted-foreground",
                        "No orders with premium data to display"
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
                            for premium in [-10, -5, 0, 5, 10, 15, 20] {
                                {
                                    let x = premium_to_x(premium as f64, width, &margins);
                                    rsx! {
                                        line {
                                            x1: "{x}",
                                            y1: "{margins.top}",
                                            x2: "{x}",
                                            y2: "{height - margins.bottom}",
                                            stroke: "currentColor",
                                            stroke_opacity: "0.05",
                                            stroke_width: "1",
                                        }
                                    }
                                }
                            }
                        }
                        {
                            let zero_x = premium_to_x(0.0, width, &margins);
                            rsx! {
                                line {
                                    x1: "{zero_x}",
                                    y1: "{margins.top}",
                                    x2: "{zero_x}",
                                    y2: "{height - margins.bottom}",
                                    stroke: "currentColor",
                                    stroke_opacity: "0.3",
                                    stroke_width: "1",
                                    stroke_dasharray: "4,4",
                                }
                            }
                        }
                        if !sell_path.is_empty() {
                            path {
                                d: "{sell_path}",
                                fill: "rgba(239, 68, 68, 0.25)",
                                stroke: "rgb(239, 68, 68)",
                                stroke_width: "2",
                                stroke_linecap: "round",
                                stroke_linejoin: "miter",
                            }
                        }
                        if !buy_path.is_empty() {
                            path {
                                d: "{buy_path}",
                                fill: "rgba(34, 197, 94, 0.25)",
                                stroke: "rgb(34, 197, 94)",
                                stroke_width: "2",
                                stroke_linecap: "round",
                                stroke_linejoin: "miter",
                            }
                        }
                        g { class: "x-axis-labels",
                            for premium in [-10i32, -5, 0, 5, 10, 15, 20] {
                                {
                                    let x = premium_to_x(premium as f64, width, &margins);
                                    let label = if premium >= 0 {
                                        format!("+{}%", premium)
                                    } else {
                                        format!("{}%", premium)
                                    };
                                    rsx! {
                                        text {
                                            x: "{x}",
                                            y: "{height - 18.0}",
                                            text_anchor: "middle",
                                            font_size: "11",
                                            fill: "currentColor",
                                            fill_opacity: "0.6",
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
                            font_size: "12",
                            fill: "currentColor",
                            fill_opacity: "0.6",
                            "Premium"
                        }
                        g { class: "y-axis-labels",
                            for (i , sats) in y_ticks.iter().enumerate() {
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
                                            fill_opacity: "0.6",
                                            "{label}"
                                        }
                                    }
                                }
                            }
                        }
                        g {
                            class: "legend",
                            transform: "translate({width - 140.0}, 12)",
                            rect {
                                x: "0",
                                y: "0",
                                width: "12",
                                height: "12",
                                fill: "rgb(34, 197, 94)",
                            }
                            text {
                                x: "18",
                                y: "10",
                                font_size: "11",
                                fill: "currentColor",
                                "Buy ({buy_count})"
                            }
                            rect {
                                x: "0",
                                y: "20",
                                width: "12",
                                height: "12",
                                fill: "rgb(239, 68, 68)",
                            }
                            text {
                                x: "18",
                                y: "30",
                                font_size: "11",
                                fill: "currentColor",
                                "Sell ({sell_count})"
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
            style: "aspect-ratio: 2/1; min-height: 200px;",
            div { class: "w-full h-full flex items-center justify-center",
                div { class: "h-32 w-3/4 bg-muted rounded" }
            }
        }
    }
}
