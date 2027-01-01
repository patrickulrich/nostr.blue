pub mod color_scales;

use dioxus::prelude::*;
use color_scales::{ColorScale, HorizontalLine, color_at};

fn nice_ticks(y_min: f64, y_max: f64, count: usize) -> Vec<f64> {
    let range = y_max - y_min;
    if range <= 0.0 {
        return vec![y_min];
    }
    let raw_step = range / count.max(1) as f64;
    let magnitude = 10_f64.powf(raw_step.log10().floor());
    let residual = raw_step / magnitude;
    let nice_step = magnitude
        * match residual {
            r if r <= 1.5 => 1.0,
            r if r <= 3.5 => 2.0,
            r if r <= 7.5 => 5.0,
            _ => 10.0,
        };
    let start = (y_min / nice_step).floor() * nice_step;
    let mut ticks: Vec<f64> = (0..=count + 2)
        .map(|i| start + i as f64 * nice_step)
        .filter(|&v| v >= y_min - nice_step * 0.5 && v <= y_max + nice_step * 0.5)
        .collect();
    ticks.dedup();
    ticks
}

fn format_tick(v: f64) -> String {
    if v == v.floor() || v.abs() >= 10.0 {
        format!("{:.0}", v)
    } else {
        format!("{:.1}", v)
    }
}

#[component]
pub fn SvgLineChart(
    #[props(default = "line".to_string())] chart_id: String,
    data: Vec<(usize, f64)>,
    x_labels: Vec<String>,
    y_min: f64,
    y_max: f64,
    color_scale: ColorScale,
    show_area_fill: bool,
    width: f64,
    height: f64,
    padding_left: f64,
    padding_right: f64,
    padding_top: f64,
    padding_bottom: f64,
    horizontal_lines: Vec<HorizontalLine>,
) -> Element {
    if data.is_empty() {
        return rsx! {
            div { class: "h-full flex items-center justify-center text-muted-foreground text-sm",
                "No data"
            }
        };
    }

    let chart_w = width - padding_left - padding_right;
    let chart_h = height - padding_top - padding_bottom;
    let y_range = y_max - y_min;

    let points: Vec<(f64, f64)> = data
        .iter()
        .map(|(i, y)| {
            let x =
                padding_left + (*i as f64 / (data.len().max(1) - 1).max(1) as f64) * chart_w;
            let cy = padding_top + chart_h - ((y - y_min) / y_range.max(0.001)) * chart_h;
            (x, cy)
        })
        .collect();

    let line_path = points
        .iter()
        .enumerate()
        .map(|(i, (x, y))| {
            if i == 0 {
                format!("M{:.1},{:.1}", x, y)
            } else {
                format!(" L{:.1},{:.1}", x, y)
            }
        })
        .collect::<String>();

    let area_path = if show_area_fill {
        let bottom_y = padding_top + chart_h;
        let first_x = points.first().map(|(x, _)| *x).unwrap_or(0.0);
        let last_x = points.last().map(|(x, _)| *x).unwrap_or(0.0);
        format!(
            "{} L{:.1},{:.1} L{:.1},{:.1} Z",
            line_path, last_x, bottom_y, first_x, bottom_y
        )
    } else {
        String::new()
    };

    let label_step = (x_labels.len() / 8).clamp(1, 4);
    let y_ticks = nice_ticks(y_min, y_max, 5);

    let x_end_grid = width - padding_right;

    rsx! {
        svg {
            "aria-hidden": "true",
            view_box: "0 0 {width} {height}",
            class: "w-full",
            style: "height: 250px; min-width: {width}px;",
            if show_area_fill {
                defs {
                    linearGradient { id: "area-grad-{chart_id}", x1: "0", y1: "0", x2: "0", y2: "1",
                        stop { offset: "0%", stop_color: "{color_at(&color_scale, data.iter().map(|(_,v)| *v).fold(f64::NEG_INFINITY, f64::max))}", stop_opacity: "0.3" }
                        stop { offset: "100%", stop_color: "{color_at(&color_scale, data.iter().map(|(_,v)| *v).fold(f64::NEG_INFINITY, f64::max))}", stop_opacity: "0.05" }
                    }
                }
                path { d: "{area_path}", fill: "url(#area-grad-{chart_id})", stroke: "none" }
            }
            g { class: "y-grid",
                for tick in &y_ticks {
                    {
                        let ly = padding_top + chart_h - ((tick - y_min) / y_range.max(0.001)) * chart_h;
                        let tick_label = format_tick(*tick);
                        let label_x = padding_left - 5.0;
                        let label_y = ly + 3.5;
                        rsx! {
                            line { x1: "{padding_left}", y1: "{ly}", x2: "{x_end_grid}", y2: "{ly}", stroke: "currentColor", stroke_opacity: "0.08", stroke_width: "1" }
                            text { x: "{label_x}", y: "{label_y}", text_anchor: "end", font_size: "10", fill: "currentColor", fill_opacity: "0.5", "{tick_label}" }
                        }
                    }
                }
            }
            for line in &horizontal_lines {
                {
                    let ly = padding_top + chart_h - ((line.value - y_min) / y_range.max(0.001)) * chart_h;
                    let dash = if line.dashed { "5,3" } else { "" };
                    let x_text = x_end_grid + 2.0;
                    let y_text = ly + 3.0;
                    rsx! {
                        line { x1: "{padding_left}", y1: "{ly}", x2: "{x_end_grid}", y2: "{ly}", stroke: "{line.color}", stroke_width: "1", stroke_dasharray: "{dash}", opacity: "0.7" }
                        text { x: "{x_text}", y: "{y_text}", font_size: "9", fill: "{line.color}", text_anchor: "start", "{line.label}" }
                    }
                }
            }
            path { d: "{line_path}", fill: "none", stroke: "{color_at(&color_scale, data.iter().map(|(_,v)| *v).sum::<f64>() / data.len().max(1) as f64)}", stroke_width: "2.5", stroke_linecap: "round", stroke_linejoin: "round" }
            for (i, label) in x_labels.iter().enumerate() {
                if i % label_step == 0 || i == x_labels.len() - 1 {
                    {
                        let x = padding_left + (i as f64 / (x_labels.len().max(1) - 1).max(1) as f64) * chart_w;
                        let y_label = height - 2.0;
                        let short_label = if label.contains('T') {
                            label.split('T').nth(1).unwrap_or(label).trim_end_matches(":00").to_string()
                        } else {
                            label.split('-').next_back().unwrap_or(label).to_string()
                        };
                        rsx! {
                            text { x: "{x}", y: "{y_label}", font_size: "9", fill: "currentColor", fill_opacity: "0.5", text_anchor: "middle", "{short_label}" }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn SvgBarChart(
    data: Vec<f64>,
    x_labels: Vec<String>,
    y_max: f64,
    bar_color: String,
    threshold_lines: Vec<HorizontalLine>,
    width: f64,
    height: f64,
    padding_left: f64,
    padding_right: f64,
    padding_top: f64,
    padding_bottom: f64,
) -> Element {
    if data.is_empty() {
        return rsx! { div {} };
    }

    let chart_w = width - padding_left - padding_right;
    let chart_h = height - padding_top - padding_bottom;
    let bar_width = (chart_w / data.len() as f64) * 0.7;
    let gap = (chart_w / data.len() as f64) * 0.3;
    let y_range = y_max.max(0.1);

    let label_step = (x_labels.len() / 8).max(1);
    let y_ticks = nice_ticks(0.0, y_max, 4);
    let x_end_grid = width - padding_right;

    rsx! {
        svg {
            "aria-hidden": "true",
            view_box: "0 0 {width} {height}",
            class: "w-full",
            style: "height: 250px; min-width: {width}px;",
            g { class: "y-grid",
                for tick in &y_ticks {
                    {
                        let ly = padding_top + chart_h - ((tick) / y_range) * chart_h;
                        let tick_label = format_tick(*tick);
                        let label_x = padding_left - 5.0;
                        let label_y = ly + 3.5;
                        rsx! {
                            line { x1: "{padding_left}", y1: "{ly}", x2: "{x_end_grid}", y2: "{ly}", stroke: "currentColor", stroke_opacity: "0.08", stroke_width: "1" }
                            text { x: "{label_x}", y: "{label_y}", text_anchor: "end", font_size: "10", fill: "currentColor", fill_opacity: "0.5", "{tick_label}" }
                        }
                    }
                }
            }
            for (i, val) in data.iter().enumerate() {
                {
                    let x = padding_left + (i as f64 / data.len() as f64) * chart_w + gap / 2.0;
                    let bar_h = (*val / y_range) * chart_h;
                    let y = padding_top + chart_h - bar_h;
                    rsx! {
                        rect { x: "{x}", y: "{y}", width: "{bar_width}", height: "{bar_h.max(0.5)}", fill: "{bar_color}", rx: "2", opacity: "0.85" }
                    }
                }
            }
            for line in &threshold_lines {
                {
                    let ly = padding_top + chart_h - ((line.value) / y_range) * chart_h;
                    let x_text = padding_left + 2.0;
                    let y_text = ly - 2.0;
                    rsx! {
                        line { x1: "{padding_left}", y1: "{ly}", x2: "{x_end_grid}", y2: "{ly}", stroke: "{line.color}", stroke_width: "1", stroke_dasharray: "4,2", opacity: "0.6" }
                        text { x: "{x_text}", y: "{y_text}", font_size: "8", fill: "{line.color}", "{line.label}" }
                    }
                }
            }
            for (i, label) in x_labels.iter().enumerate() {
                if i % label_step == 0 || i == x_labels.len() - 1 {
                    {
                        let x = padding_left + (i as f64 / data.len() as f64) * chart_w + (chart_w / data.len() as f64) / 2.0;
                        let y_label = height - 2.0;
                        rsx! {
                            text { x: "{x}", y: "{y_label}", font_size: "8", fill: "currentColor", fill_opacity: "0.5", text_anchor: "middle", "{label}" }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn ArcProgress(
    value: f64,
    max: f64,
    arc_angle: f64,
    color: String,
    size: f64,
    center_text: String,
    sublabel: String,
) -> Element {
    let center = size / 2.0;
    let radius = center * 0.75;
    let stroke_w = size * 0.08;

    let start_angle = 270.0 - arc_angle / 2.0;
    let circumference = 2.0 * std::f64::consts::PI * radius;
    let arc_length = (arc_angle / 360.0) * circumference;
    let progress = (value / max.max(0.001)).min(1.0);
    let progress_length = progress * arc_length;
    let dashoffset = arc_length - progress_length;

    let bg_dasharray = format!("{}", arc_length);
    let fg_dasharray = format!("{}", arc_length);

    let text_y = center - 4.0;
    let sub_y = center + size * 0.12;
    let font_big = size * 0.22;
    let font_small = size * 0.09;

    rsx! {
        svg {
            "aria-hidden": "true",
            view_box: "0 0 {size} {size}",
            class: "w-full h-full",
            circle {
                cx: "{center}",
                cy: "{center}",
                r: "{radius}",
                fill: "none",
                stroke: "var(--color-border)",
                stroke_width: "{stroke_w}",
                stroke_dasharray: "{bg_dasharray}",
                stroke_dashoffset: "0",
                transform: "rotate({start_angle} {center} {center})",
                stroke_linecap: "round",
            }
            circle {
                cx: "{center}",
                cy: "{center}",
                r: "{radius}",
                fill: "none",
                stroke: "{color}",
                stroke_width: "{stroke_w}",
                stroke_dasharray: "{fg_dasharray}",
                stroke_dashoffset: "{dashoffset}",
                transform: "rotate({start_angle} {center} {center})",
                stroke_linecap: "round",
                style: "transition: stroke-dashoffset 0.8s ease",
            }
            text { x: "{center}", y: "{text_y}", text_anchor: "middle", dominant_baseline: "middle", font_size: "{font_big}", font_weight: "bold", fill: "var(--color-foreground)", "{center_text}" }
            text { x: "{center}", y: "{sub_y}", text_anchor: "middle", dominant_baseline: "middle", font_size: "{font_small}", fill: "var(--color-muted-foreground)", "{sublabel}" }
        }
    }
}

#[component]
pub fn WindCompass(
    direction: f64,
    speed: f64,
    speed_unit_label: String,
    size: f64,
) -> Element {
    let center = size / 2.0;
    let radius = center * 0.7;
    let arrow_len = radius * 0.65;

    let rad = (direction - 90.0).to_radians();
    let tip_x = center + arrow_len * rad.cos();
    let tip_y = center + arrow_len * rad.sin();
    let base_x = center - arrow_len * 0.3 * rad.cos();
    let base_y = center - arrow_len * 0.3 * rad.sin();

    let perp_x = 6.0 * rad.sin();
    let perp_y = -6.0 * rad.cos();

    let arrow_path = format!(
        "M{:.1},{:.1} L{:.1},{:.1} L{:.1},{:.1} L{:.1},{:.1} Z",
        tip_x, tip_y, base_x + perp_x, base_y + perp_y, base_x - perp_x, base_y - perp_y,
        tip_x, tip_y
    );

    let south_y = size - 3.0;
    let west_x_text = 8.0;
    let east_x_text = size - 8.0;
    let center_offset = center + 3.0;
    let center_up = center - 8.0;
    let center_down = center + 8.0;

    rsx! {
        svg {
            "aria-hidden": "true",
            view_box: "0 0 {size} {size}",
            class: "w-full h-full",
            circle { cx: "{center}", cy: "{center}", r: "{radius}", fill: "none", stroke: "var(--color-border)", stroke_width: "1.5" }
            text { x: "{center}", y: "10", text_anchor: "middle", font_size: "10", font_weight: "bold", fill: "var(--color-muted-foreground)", "N" }
            text { x: "{center}", y: "{south_y}", text_anchor: "middle", font_size: "10", fill: "var(--color-muted-foreground)", "S" }
            text { x: "{west_x_text}", y: "{center_offset}", text_anchor: "middle", font_size: "10", fill: "var(--color-muted-foreground)", "W" }
            text { x: "{east_x_text}", y: "{center_offset}", text_anchor: "middle", font_size: "10", fill: "var(--color-muted-foreground)", "E" }
            path { d: "{arrow_path}", fill: "var(--color-foreground)", opacity: "0.8" }
            text { x: "{center}", y: "{center_up}", text_anchor: "middle", dominant_baseline: "middle", font_size: "11", font_weight: "bold", fill: "var(--color-foreground)", "{speed:.0}" }
            text { x: "{center}", y: "{center_down}", text_anchor: "middle", dominant_baseline: "middle", font_size: "7", fill: "var(--color-muted-foreground)", "{speed_unit_label}" }
        }
    }
}

#[component]
pub fn SunArc(
    sunrise_hour: f64,
    sunset_hour: f64,
    current_hour: f64,
    is_day: bool,
    size: f64,
) -> Element {
    let width = size * 1.2;
    let height = size * 0.7;
    let center_x = width / 2.0;
    let center_y = height * 0.85;
    let radius = width * 0.42;

    let day_length = (sunset_hour - sunrise_hour).max(0.1);
    let progress = if is_day {
        ((current_hour - sunrise_hour) / day_length).clamp(0.0, 1.0)
    } else if current_hour < sunrise_hour {
        0.0
    } else {
        1.0
    };

    let arc_points = 60;
    let bg_path = (0..=arc_points)
        .map(|i| {
            let t = i as f64 / arc_points as f64;
            let angle = std::f64::consts::PI * (1.0 - t);
            let x = center_x + radius * angle.cos();
            let y = center_y - radius * angle.sin();
            if i == 0 {
                format!("M{x:.1},{y:.1}")
            } else {
                format!(" L{x:.1},{y:.1}")
            }
        })
        .collect::<String>();

    let filled_end = (progress * arc_points as f64).round() as i32;
    let fg_path = (0..=filled_end.min(arc_points))
        .map(|i| {
            let t = i as f64 / arc_points as f64;
            let angle = std::f64::consts::PI * (1.0 - t);
            let x = center_x + radius * angle.cos();
            let y = center_y - radius * angle.sin();
            if i == 0 {
                format!("M{x:.1},{y:.1}")
            } else {
                format!(" L{x:.1},{y:.1}")
            }
        })
        .collect::<String>();

    let sun_angle = std::f64::consts::PI * (1.0 - progress);
    let sun_x = center_x + radius * sun_angle.cos();
    let sun_y = center_y - radius * sun_angle.sin();

    let dot_r = size * 0.055;
    let color = if is_day { "#fbbf24" } else { "#94a3b8" };

    rsx! {
        svg {
            "aria-hidden": "true",
            view_box: "0 0 {width} {height}",
            class: "w-full h-full",
            path { d: "{bg_path}", fill: "none", stroke: "var(--color-border)", stroke_width: "2", stroke_linecap: "round" }
            if progress > 0.0 && progress < 1.0 {
                path { d: "{fg_path}", fill: "none", stroke: "{color}", stroke_width: "2.5", stroke_linecap: "round", opacity: "0.7" }
                circle { cx: "{sun_x}", cy: "{sun_y}", r: "{dot_r}", fill: "{color}" }
            }
        }
    }
}

#[component]
pub fn WaterFill(percent: f64, width: f64, height: f64) -> Element {
    let clamped = percent.clamp(0.0, 100.0);
    let water_level = height * (1.0 - clamped / 100.0);
    let amplitude = height * 0.025;
    let wave_length = width / 1.5;
    let segments = 24;

    let mut points: Vec<(f64, f64)> = Vec::with_capacity(segments + 1);
    for i in 0..=segments {
        let t = i as f64 / segments as f64;
        let x = t * width;
        let y = water_level + amplitude * (t * wave_length * std::f64::consts::TAU / wave_length).sin();
        points.push((x, y));
    }

    let mut path = format!("M0,{:.2}", height);
    path.push_str(&format!(" L0,{:.2}", points[0].1));
    for (x, y) in points.iter().skip(1) {
        path.push_str(&format!(" L{:.2},{:.2}", x, y));
    }
    path.push_str(&format!(" L{:.2},{:.2} Z", width, height));

    rsx! {
        svg {
            "aria-hidden": "true",
            view_box: "0 0 {width} {height}",
            preserve_aspect_ratio: "none",
            class: "w-full h-full",
            path { d: "{path}", fill: "#3b82f6", fill_opacity: "0.25", stroke: "none" }
        }
    }
}

#[component]
pub fn AqiGradientBar(
    aqi: f64,
    max: f64,
    width: f64,
    #[props(default = "aqi".to_string())] chart_id: String,
) -> Element {
    let height = 6.0_f64;
    let safe_max = if max.is_finite() && max > 0.0 { max } else { 1.0 };
    let clamped_aqi = if aqi.is_finite() {
        aqi.clamp(0.0, safe_max)
    } else {
        0.0
    };
    let safe_width = if width.is_finite() && width > 0.0 {
        width
    } else {
        100.0
    };
    let dot_x = (clamped_aqi / safe_max) * safe_width;
    let dot_y = height / 2.0;

    rsx! {
        svg {
            "aria-hidden": "true",
            view_box: "0 0 {width} {height}",
            class: "w-full",
            defs {
                linearGradient { id: "aqi-grad-{chart_id}", x1: "0", y1: "0", x2: "1", y2: "0",
                    stop { offset: "0%", stop_color: "#4CAF50" }
                    stop { offset: "10%", stop_color: "#8BC34A" }
                    stop { offset: "20%", stop_color: "#FFEB3B" }
                    stop { offset: "30%", stop_color: "#FF9800" }
                    stop { offset: "40%", stop_color: "#F44336" }
                    stop { offset: "60%", stop_color: "#9C27B0" }
                    stop { offset: "100%", stop_color: "#7E0023" }
                }
            }
            rect { x: "0", y: "0", width: "{width}", height: "{height}", rx: "3", fill: "url(#aqi-grad-{chart_id})" }
            circle { cx: "{dot_x}", cy: "{dot_y}", r: "4", fill: "white", stroke: "var(--color-foreground)", stroke_width: "1.5" }
        }
    }
}

/// Accurate SVG moon phase disk (0° = New Moon, 180° = Full Moon).
#[component]
pub fn MoonPhaseSvg(phase_degrees: f64, #[props(default = 20.0)] size: f64) -> Element {
    let norm = phase_degrees.rem_euclid(360.0);
    let rad = norm.to_radians();
    // cos(phase): 1 at new, 0 at quarter, -1 at full
    let rx = (rad.cos().abs() * 9.0).max(0.2);
    let waxing = norm < 180.0;
    let gibbous = (90.0..=270.0).contains(&norm);
    let lit_sweep = if waxing { 1 } else { 0 };
    let term_sweep = if gibbous { lit_sweep } else { 1 - lit_sweep };
    let lit_path = format!(
        "M 12 3 A 9 9 0 0 {lit_sweep} 12 21 A {rx:.2} 9 0 0 {term_sweep} 12 3 Z"
    );

    rsx! {
        svg {
            "aria-hidden": "true",
            view_box: "0 0 24 24",
            width: "{size}",
            height: "{size}",
            class: "shrink-0",
            circle { cx: "12", cy: "12", r: "9", fill: "var(--color-muted)", stroke: "var(--color-border)", stroke_width: "1" }
            if norm > 5.0 && norm < 355.0 {
                path { d: "{lit_path}", fill: "#fde68a" }
            }
        }
    }
}

fn compute_temp_range_geometry(
    day_min: f64,
    day_max: f64,
    global_min: f64,
    global_max: f64,
    current_temp: Option<f64>,
) -> (f64, f64, Option<f64>) {
    if !global_min.is_finite() || !global_max.is_finite() {
        return (0.0, 100.0, None);
    }
    let span = (global_max - global_min).max(1.0);
    if !span.is_finite() {
        return (0.0, 100.0, None);
    }
    let raw_left = if day_min.is_finite() {
        ((day_min - global_min) / span) * 100.0
    } else {
        0.0
    };
    let left_pct = if raw_left.is_finite() {
        raw_left.clamp(0.0, 96.0)
    } else {
        0.0
    };
    let min_right = (left_pct + 4.0).min(100.0);
    let raw_right = if day_max.is_finite() {
        ((day_max - global_min) / span) * 100.0
    } else {
        100.0
    };
    let right_pct = if raw_right.is_finite() {
        raw_right.clamp(min_right, 100.0)
    } else {
        100.0
    };
    let width_pct = (right_pct - left_pct).max(4.0);
    let dot_pct = current_temp.and_then(|t| {
        if !t.is_finite() {
            return None;
        }
        let raw_dot = ((t - global_min) / span) * 100.0;
        raw_dot.is_finite().then(|| raw_dot.clamp(left_pct, right_pct))
    });
    (left_pct, width_pct, dot_pct)
}

/// Global-range-normalized gradient temperature spectrum bar for 10-day forecast rows.
#[component]
pub fn TempRangeBar(
    day_min: f64,
    day_max: f64,
    global_min: f64,
    global_max: f64,
    #[props(default)] current_temp: Option<f64>,
) -> Element {
    let (left_pct, width_pct, dot_pct) =
        compute_temp_range_geometry(day_min, day_max, global_min, global_max, current_temp);

    rsx! {
        div { class: "relative h-1.5 flex-1 rounded-full bg-muted/80 overflow-visible",
            div {
                class: "absolute top-0 bottom-0 rounded-full bg-gradient-to-r from-sky-400 via-amber-400 to-orange-500",
                style: "left: {left_pct:.1}%; width: {width_pct:.1}%;",
            }
            if let Some(dot) = dot_pct {
                div {
                    class: "absolute top-1/2 -translate-y-1/2 -translate-x-1/2 w-2.5 h-2.5 rounded-full bg-background border-2 border-foreground shadow-xs",
                    style: "left: {dot:.1}%;",
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::compute_temp_range_geometry;

    #[test]
    fn temp_range_geometry_handles_nan_and_infinite_inputs_without_panicking() {
        let (left, width, dot) =
            compute_temp_range_geometry(f64::NAN, f64::NAN, 0.0, 30.0, Some(f64::NAN));
        assert!(left.is_finite() && (0.0..=96.0).contains(&left));
        assert!(width.is_finite() && width >= 4.0);
        assert!(dot.is_none());

        let (left2, width2, dot2) =
            compute_temp_range_geometry(10.0, f64::NAN, 0.0, 30.0, Some(15.0));
        assert!(left2.is_finite() && width2.is_finite());
        assert!(dot2.is_some_and(|d| d.is_finite()));

        let (left3, width3, dot3) = compute_temp_range_geometry(
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NAN,
            f64::INFINITY,
            Some(20.0),
        );
        assert_eq!((left3, width3, dot3), (0.0, 100.0, None));
    }
}
