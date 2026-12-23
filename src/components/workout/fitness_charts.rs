//! Zero-dependency responsive SVG Fitness Visualizations & Encrypted Goals Modal.
//!
//! Renders the My Fitness dashboard from [`FitnessInsights`]:
//! - [`GoalRingsCard`]: circular SVG progress rings + completed-days pace fairness + weekly streak pill
//! - [`WeeklyTrendChart`]: 12-week stacked SVG bar chart with fixed top-3 categorical palette + goal line
//! - [`ConsistencyHeatmap`]: 18-week × 7-day SVG activity calendar heatmap
//! - [`TrainingPatternsCard`]: Weekday & Daypart training distribution bars
//! - [`ActivityMixCard`]: Last-4-week activity mix with % delta vs prior 4 weeks
//! - [`PersonalRecordsCard`]: PR cards in viewer's `WorkoutUnits` with `"New"` this-week badge
//! - [`RecentTrainingLog`]: unified Nostr + Health Connect log with click-to-open & quick publish
//! - [`FitnessGoalsModal`]: accessible editor for encrypted NIP-78 `FitnessGoals`

use crate::components::icons::{
    AwardIcon, BarChartIcon, CalendarDaysIcon, ClockIcon, EditIcon, FlameIcon, HeartPulseIcon,
    PlusIcon, TrendingUpIcon,
};
use crate::components::workout::exercise_type_icon::ExerciseTypeIcon;
use crate::components::workout::units::{self, WorkoutUnits};
use crate::components::Modal;
use crate::routes::Route;
use crate::stores::fitness_store;
use crate::utils::format::format_relative_time_or;
use crate::utils::nips::nip101e::{
    format_duration_time, ExerciseType, METERS_PER_MILE,
};
use crate::utils::nips::nip19_urls::note_route_id;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostrblue_protocol::fitness_insights::{
    ActivityMixRow, DistanceGoal, FitnessGoals, FitnessInsights, GoalPaceStatus,
    PersonalRecord, PersonalRecordKind, TrainingEntry, TrainingSource,
};
use std::time::Duration;

/// Fixed semantic categorical palette for top-3 activities + Other.
const TOP_ACTIVITY_FILLS: [&str; 4] = [
    "#3b82f6", // blue-500 (Primary activity)
    "#10b981", // emerald-500 (Secondary activity)
    "#f59e0b", // amber-500 (Tertiary activity)
    "#94a3b8", // slate-400 (Other)
];

const TOP_ACTIVITY_DOT_CLASSES: [&str; 4] = [
    "bg-blue-500",
    "bg-emerald-500",
    "bg-amber-500",
    "bg-slate-400",
];

fn pace_badge_class(pace: GoalPaceStatus) -> &'static str {
    match pace {
        GoalPaceStatus::Met => "bg-emerald-500/15 text-emerald-600 dark:text-emerald-400",
        GoalPaceStatus::OnTrack => "bg-blue-500/12 text-blue-600 dark:text-blue-400",
        GoalPaceStatus::Behind => "bg-amber-500/15 text-amber-600 dark:text-amber-400",
    }
}

/// Circular SVG progress ring hero card for weekly goals + weekly streak pill.
#[component]
pub fn GoalRingsCard(
    insights: FitnessInsights,
    units_pref: WorkoutUnits,
    on_edit_goals: EventHandler<()>,
) -> Element {
    let w = &insights.this_week;
    let streak = &insights.streak;

    let mins_pct = if w.active_minutes_goal > 0 {
        (f64::from(w.active_minutes) / f64::from(w.active_minutes_goal)).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let workouts_pct = if w.workouts_goal > 0 {
        (f64::from(w.workouts) / f64::from(w.workouts_goal)).clamp(0.0, 1.0)
    } else {
        1.0
    };
    let days_pct = if w.active_days_goal > 0 {
        (f64::from(w.active_days) / f64::from(w.active_days_goal)).clamp(0.0, 1.0)
    } else {
        1.0
    };

    let dist_ring: Option<(String, String, f64, GoalPaceStatus)> =
        w.distance_goal.as_ref().map(|dg| {
            let (cur_val, unit) = units::format_distance_parts(w.distance_meters, units_pref);
            let (goal_val, _) =
                units::format_distance_parts(f64::from(dg.weekly_meters), units_pref);
            let pct = if dg.weekly_meters > 0 {
                (w.distance_meters / f64::from(dg.weekly_meters)).clamp(0.0, 1.0)
            } else {
                1.0
            };
            (
                format!("{cur_val} {unit}"),
                format!("of {goal_val} {unit} {}", dg.exercise.hashtag()),
                pct,
                w.distance_pace.unwrap_or(GoalPaceStatus::OnTrack),
            )
        });

    let has_dist_ring = dist_ring.is_some();

    rsx! {
        section { class: "bg-card border border-border/60 rounded-2xl p-4 sm:p-5 space-y-4",
            div { class: "flex flex-wrap items-center justify-between gap-2",
                div {
                    h2 { class: "text-sm sm:text-base font-bold text-foreground", "This Week" }
                    p { class: "text-xs text-muted-foreground",
                        "Day {w.completed_days_in_week + 1} of 7 · movement goals exclude diet, fasting & meditation"
                    }
                }
                div { class: "flex items-center gap-2",
                    // Weekly-goal streak hero pill
                    div {
                        class: "inline-flex items-center gap-1.5 px-3 py-1 rounded-full bg-orange-500/12 border border-orange-500/25 text-orange-600 dark:text-orange-400 text-xs font-semibold",
                        title: "Weekly goal streak (rest-day safe). Best: {streak.best_weeks} weeks.",
                        FlameIcon { class: "w-3.5 h-3.5".to_string() }
                        span { class: "tabular-nums",
                            {if streak.current_weeks == 1 {
                                "1 wk streak".to_string()
                            } else {
                                format!("{} wk streak", streak.current_weeks)
                            }}
                        }
                        if streak.best_weeks > streak.current_weeks {
                            span { class: "text-[11px] font-normal opacity-80",
                                "· best {streak.best_weeks}"
                            }
                        }
                    }

                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full border border-border/70 bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                        onclick: move |_| on_edit_goals.call(()),
                        EditIcon { class: "w-3 h-3".to_string() }
                        span { "Goals" }
                    }
                }
            }

            // Responsive SVG Goal Rings Grid
            div {
                class: if has_dist_ring {
                    "grid grid-cols-2 lg:grid-cols-4 gap-3"
                } else {
                    "grid grid-cols-1 sm:grid-cols-3 gap-3"
                },
                RingMetricTile {
                    label: "Active Minutes".to_string(),
                    value: format!("{}m", w.active_minutes),
                    target_text: format!("of {} min", w.active_minutes_goal),
                    progress: mins_pct,
                    stroke_color: "#3b82f6".to_string(),
                    pace: w.minutes_pace,
                }
                RingMetricTile {
                    label: "Workouts".to_string(),
                    value: w.workouts.to_string(),
                    target_text: format!("of {} sessions", w.workouts_goal),
                    progress: workouts_pct,
                    stroke_color: "#10b981".to_string(),
                    pace: w.workouts_pace,
                }
                RingMetricTile {
                    label: "Active Days".to_string(),
                    value: w.active_days.to_string(),
                    target_text: format!("of {} days", w.active_days_goal),
                    progress: days_pct,
                    stroke_color: "#8b5cf6".to_string(),
                    pace: w.active_days_pace,
                }
                if let Some((val, target, pct, pace)) = dist_ring {
                    RingMetricTile {
                        label: "Distance Goal".to_string(),
                        value: val,
                        target_text: target,
                        progress: pct,
                        stroke_color: "#f59e0b".to_string(),
                        pace,
                    }
                }
            }

            // Subtle weekly bonus totals row
            if w.total_calories > 0 || w.total_elevation_meters > 0.0 {
                div { class: "flex flex-wrap items-center gap-4 pt-2 border-t border-border/50 text-xs text-muted-foreground",
                    if w.total_calories > 0 {
                        span { class: "tabular-nums",
                            strong { class: "text-foreground font-semibold", "{w.total_calories}" }
                            " kcal burned this week"
                        }
                    }
                    if w.total_elevation_meters > 0.0 {
                        span { class: "tabular-nums",
                            strong { class: "text-foreground font-semibold",
                                "{units::format_elevation(w.total_elevation_meters, units_pref)}"
                            }
                            " climbed"
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn RingMetricTile(
    label: String,
    value: String,
    target_text: String,
    progress: f64,
    stroke_color: String,
    pace: GoalPaceStatus,
) -> Element {
    let radius = 34.0f64;
    let circumference = 2.0 * std::f64::consts::PI * radius;
    let dash_offset = circumference * (1.0 - progress.clamp(0.0, 1.0));
    let pct_int = (progress.clamp(0.0, 1.0) * 100.0).round() as u32;

    rsx! {
        div { class: "flex items-center gap-3 p-3 rounded-xl bg-muted/35 border border-border/50",
            div { class: "relative w-[76px] h-[76px] shrink-0",
                svg {
                    class: "w-full h-full -rotate-90",
                    view_box: "0 0 84 84",
                    role: "img",
                    "aria-label": "{label}: {pct_int}%",
                    circle {
                        cx: "42",
                        cy: "42",
                        r: "34",
                        fill: "none",
                        stroke: "currentColor",
                        class: "text-muted/70",
                        stroke_width: "7",
                    }
                    circle {
                        cx: "42",
                        cy: "42",
                        r: "34",
                        fill: "none",
                        stroke: "{stroke_color}",
                        stroke_width: "7",
                        stroke_linecap: "round",
                        stroke_dasharray: "{circumference:.2}",
                        stroke_dashoffset: "{dash_offset:.2}",
                    }
                }
                div { class: "absolute inset-0 flex items-center justify-center",
                    span { class: "text-sm font-bold text-foreground tabular-nums", "{value}" }
                }
            }
            div { class: "min-w-0 flex-1 space-y-1",
                p { class: "text-xs font-semibold text-foreground truncate", "{label}" }
                p { class: "text-[11px] text-muted-foreground truncate", "{target_text}" }
                span { class: "inline-block px-2 py-0.5 rounded-full text-[10px] font-semibold {pace_badge_class(pace)}",
                    "{pace.label()}"
                }
            }
        }
    }
}

/// 12-week stacked categorical SVG bar chart with dashed weekly goal line.
#[component]
pub fn WeeklyTrendChart(insights: FitnessInsights) -> Element {
    let weeks = &insights.weekly_trend_12w;
    let goal_mins = insights.this_week.active_minutes_goal;
    let max_val = weeks
        .iter()
        .map(|w| w.total_minutes)
        .max()
        .unwrap_or(0)
        .max(goal_mins)
        .max(60);
    // Round y-axis ceiling up to nearest 30 minutes
    let y_max = max_val.div_ceil(30) * 30;

    let chart_left = 36.0f64;
    let chart_top = 12.0f64;
    let chart_h = 136.0f64;
    let chart_w = 548.0f64;
    let bar_slot = chart_w / 12.0;
    let bar_w = 24.0f64;

    let goal_y = if goal_mins > 0 {
        Some(chart_top + chart_h * (1.0 - (f64::from(goal_mins) / f64::from(y_max)).min(1.0)))
    } else {
        None
    };

    rsx! {
        section { class: "bg-card border border-border/60 rounded-2xl p-4 sm:p-5 space-y-3",
            div { class: "flex flex-wrap items-center justify-between gap-2",
                div { class: "flex items-center gap-2",
                    BarChartIcon { class: "w-4 h-4 text-blue-500".to_string() }
                    h2 { class: "text-sm font-bold text-foreground", "12-Week Active Minutes" }
                }
                // Categorical legend
                div { class: "flex flex-wrap items-center gap-3 text-[11px] text-muted-foreground",
                    for (idx, ex) in insights.top_activities.iter().enumerate() {
                        span { key: "leg-{ex.code()}", class: "inline-flex items-center gap-1.5",
                            span { class: "w-2.5 h-2.5 rounded-xs {TOP_ACTIVITY_DOT_CLASSES[idx]}" }
                            span { "{ex.hashtag()}" }
                        }
                    }
                    span { class: "inline-flex items-center gap-1.5",
                        span { class: "w-2.5 h-2.5 rounded-xs {TOP_ACTIVITY_DOT_CLASSES[3]}" }
                        span { "Other" }
                    }
                }
            }

            div { class: "w-full overflow-x-auto scrollbar-none",
                svg {
                    class: "w-full min-w-[420px] h-auto",
                    view_box: "0 0 600 176",
                    role: "img",
                    "aria-label": "12-week active minutes stacked bar chart",

                    // Horizontal gridlines (0%, 50%, 100%)
                    for (frac, lbl) in [(0.0, y_max), (0.5, y_max / 2), (1.0, 0)] {
                        {
                            let y = chart_top + chart_h * frac;
                            rsx! {
                                line {
                                    key: "grid-{lbl}",
                                    x1: "{chart_left}",
                                    y1: "{y:.1}",
                                    x2: "{chart_left + chart_w}",
                                    y2: "{y:.1}",
                                    stroke: "currentColor",
                                    class: "text-border/50",
                                    stroke_width: "1",
                                }
                                text {
                                    x: "{chart_left - 6.0}",
                                    y: "{y + 3.5:.1}",
                                    text_anchor: "end",
                                    class: "fill-muted-foreground text-[9px]",
                                    "{lbl}m"
                                }
                            }
                        }
                    }

                    // Dashed weekly goal line
                    if let Some(gy) = goal_y {
                        line {
                            x1: "{chart_left}",
                            y1: "{gy:.1}",
                            x2: "{chart_left + chart_w}",
                            y2: "{gy:.1}",
                            stroke: "#10b981",
                            stroke_width: "1.2",
                            stroke_dasharray: "4 3",
                            opacity: "0.85",
                        }
                    }

                    // Stacked bars for each of the 12 weeks
                    for (i, wk) in weeks.iter().enumerate() {
                        {
                            let x = chart_left + (i as f64) * bar_slot + (bar_slot - bar_w) / 2.0;
                            let mut cursor_y = chart_top + chart_h;
                            let mut segments: Vec<(f64, f64, &'static str)> = Vec::new();
                            for (cat_idx, mins) in wk.top_minutes.iter().enumerate() {
                                if *mins > 0 {
                                    let h = (f64::from(*mins) / f64::from(y_max)) * chart_h;
                                    cursor_y -= h;
                                    segments.push((cursor_y, h.max(1.5), TOP_ACTIVITY_FILLS[cat_idx.min(2)]));
                                }
                            }
                            if wk.other_minutes > 0 {
                                let h = (f64::from(wk.other_minutes) / f64::from(y_max)) * chart_h;
                                cursor_y -= h;
                                segments.push((cursor_y, h.max(1.5), TOP_ACTIVITY_FILLS[3]));
                            }
                            let show_label = i % 2 == 1 || i == 11;
                            rsx! {
                                g { key: "wk-{wk.week_start_day}",
                                    title { "{wk.label}: {wk.total_minutes} min ({wk.workouts} workouts)" }
                                    for (s_idx, (sy, sh, fill)) in segments.into_iter().enumerate() {
                                        rect {
                                            key: "seg-{s_idx}",
                                            x: "{x:.1}",
                                            y: "{sy:.1}",
                                            width: "{bar_w:.1}",
                                            height: "{sh:.1}",
                                            rx: "3",
                                            fill: "{fill}",
                                        }
                                    }
                                    if wk.total_minutes == 0 {
                                        rect {
                                            x: "{x:.1}",
                                            y: "{chart_top + chart_h - 2.0:.1}",
                                            width: "{bar_w:.1}",
                                            height: "2",
                                            rx: "1",
                                            fill: "currentColor",
                                            class: "text-muted/60",
                                        }
                                    }
                                    if show_label {
                                        text {
                                            x: "{x + bar_w / 2.0:.1}",
                                            y: "{chart_top + chart_h + 16.0:.1}",
                                            text_anchor: "middle",
                                            class: if i == 11 {
                                                "fill-foreground font-semibold text-[9px]"
                                            } else {
                                                "fill-muted-foreground text-[9px]"
                                            },
                                            "{wk.label}"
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

/// 18-week × 7-day SVG activity consistency heatmap.
#[component]
pub fn ConsistencyHeatmap(insights: FitnessInsights) -> Element {
    let days = &insights.heatmap_18w;
    let cell = 13.0f64;
    let gap = 3.0f64;
    let pitch = cell + gap;
    let left_pad = 24.0f64;
    let top_pad = 6.0f64;

    rsx! {
        section { class: "bg-card border border-border/60 rounded-2xl p-4 sm:p-5 space-y-3",
            div { class: "flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2",
                    CalendarDaysIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                    h2 { class: "text-sm font-bold text-foreground", "18-Week Consistency" }
                }
                div { class: "flex items-center gap-1 text-[10px] text-muted-foreground",
                    span { "Less" }
                    for lvl_cls in [
                        "bg-muted/70",
                        "bg-emerald-500/25",
                        "bg-emerald-500/50",
                        "bg-emerald-500/75",
                        "bg-emerald-500",
                    ] {
                        span { class: "w-2.5 h-2.5 rounded-[2px] {lvl_cls}" }
                    }
                    span { "More" }
                }
            }

            div { class: "w-full overflow-x-auto scrollbar-none",
                svg {
                    class: "w-full min-w-[320px] h-auto",
                    view_box: "0 0 320 120",
                    role: "img",
                    "aria-label": "18-week workout consistency heatmap",

                    for (row_idx, lbl) in [(0usize, "M"), (2, "W"), (4, "F"), (6, "S")] {
                        text {
                            key: "hm-row-{row_idx}",
                            x: "16",
                            y: "{top_pad + (row_idx as f64) * pitch + 10.0:.1}",
                            text_anchor: "end",
                            class: "fill-muted-foreground text-[8px]",
                            "{lbl}"
                        }
                    }

                    for (idx, cell_day) in days.iter().enumerate() {
                        {
                            let col = idx / 7;
                            let row = idx % 7;
                            let x = left_pad + (col as f64) * pitch;
                            let y = top_pad + (row as f64) * pitch;
                            let (fill_cls, opacity) = if cell_day.is_future {
                                ("text-muted/25", "0.4")
                            } else {
                                match cell_day.level {
                                    0 => ("text-muted/70", "1"),
                                    1 => ("text-emerald-500", "0.28"),
                                    2 => ("text-emerald-500", "0.52"),
                                    3 => ("text-emerald-500", "0.78"),
                                    _ => ("text-emerald-500", "1"),
                                }
                            };
                            rsx! {
                                rect {
                                    key: "hm-{cell_day.day}",
                                    x: "{x:.1}",
                                    y: "{y:.1}",
                                    width: "{cell:.1}",
                                    height: "{cell:.1}",
                                    rx: "2.5",
                                    fill: "currentColor",
                                    opacity: "{opacity}",
                                    class: "{fill_cls}",
                                    stroke: if cell_day.is_today { "#3b82f6" } else { "none" },
                                    stroke_width: if cell_day.is_today { "1.5" } else { "0" },
                                    title {
                                        "{cell_day.label}: {cell_day.minutes} min ({cell_day.workouts} sessions)"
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

/// Weekday & Daypart training patterns card.
#[component]
pub fn TrainingPatternsCard(insights: FitnessInsights) -> Element {
    let max_wd = insights
        .weekday_profile
        .iter()
        .map(|w| w.workouts)
        .max()
        .unwrap_or(1)
        .max(1);
    let max_dp = insights
        .daypart_profile
        .iter()
        .map(|d| d.workouts)
        .max()
        .unwrap_or(1)
        .max(1);

    rsx! {
        section { class: "bg-card border border-border/60 rounded-2xl p-4 sm:p-5 space-y-4",
            div { class: "flex items-center gap-2",
                ClockIcon { class: "w-4 h-4 text-violet-500".to_string() }
                h2 { class: "text-sm font-bold text-foreground", "Training Rhythms (26w)" }
            }

            // Weekday rhythm
            div { class: "space-y-1.5",
                p { class: "text-[11px] font-semibold uppercase tracking-wide text-muted-foreground",
                    "By Weekday"
                }
                div { class: "grid grid-cols-7 gap-1.5 items-end h-20 pt-2",
                    for wd in insights.weekday_profile.iter() {
                        {
                            let pct = ((f64::from(wd.workouts) / f64::from(max_wd)) * 100.0).round() as u32;
                            let bar_h = if wd.workouts == 0 { 4 } else { pct.max(14) };
                            rsx! {
                                div {
                                    key: "wd-{wd.short_label}",
                                    class: "flex flex-col items-center gap-1 h-full justify-end",
                                    title: "{wd.short_label}: {wd.workouts} sessions ({wd.minutes} min)",
                                    div { class: "w-full flex-1 flex items-end justify-center",
                                        div {
                                            class: if wd.workouts > 0 {
                                                "w-full max-w-[22px] rounded-t-md bg-violet-500/80"
                                            } else {
                                                "w-full max-w-[22px] rounded-t-md bg-muted/60"
                                            },
                                            style: "height: {bar_h}%;",
                                        }
                                    }
                                    span { class: "text-[10px] text-muted-foreground", "{wd.short_label}" }
                                }
                            }
                        }
                    }
                }
            }

            // Daypart rhythm
            div { class: "space-y-2 pt-2 border-t border-border/50",
                p { class: "text-[11px] font-semibold uppercase tracking-wide text-muted-foreground",
                    "By Time of Day"
                }
                div { class: "space-y-1.5",
                    for dp in insights.daypart_profile.iter() {
                        {
                            let pct = ((f64::from(dp.workouts) / f64::from(max_dp)) * 100.0).round() as u32;
                            rsx! {
                                div { key: "dp-{dp.label}", class: "flex items-center gap-2 text-xs",
                                    span { class: "w-20 text-foreground font-medium truncate", "{dp.label}" }
                                    div { class: "flex-1 h-2 rounded-full bg-muted/70 overflow-hidden",
                                        div {
                                            class: "h-full rounded-full bg-blue-500/80",
                                            style: "width: {pct}%;",
                                        }
                                    }
                                    span { class: "w-10 text-right text-[11px] text-muted-foreground tabular-nums",
                                        "{dp.workouts}"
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

/// Last-4-week Activity Mix & Prior-4-Week Delta Card.
#[component]
pub fn ActivityMixCard(mix: Vec<ActivityMixRow>) -> Element {
    rsx! {
        section { class: "bg-card border border-border/60 rounded-2xl p-4 sm:p-5 space-y-3",
            div { class: "flex items-center gap-2",
                TrendingUpIcon { class: "w-4 h-4 text-blue-500".to_string() }
                h2 { class: "text-sm font-bold text-foreground", "4-Week Activity Mix" }
            }

            if mix.is_empty() {
                p { class: "text-xs text-muted-foreground py-4 text-center",
                    "Log workouts over the next 4 weeks to track activity mix and momentum."
                }
            } else {
                div { class: "space-y-2.5",
                    for (idx, row) in mix.iter().take(6).enumerate() {
                        {
                            let bar_pct = (row.share * 100.0).round() as u32;
                            let dot_cls = TOP_ACTIVITY_DOT_CLASSES[idx.min(3)];
                            rsx! {
                                div { key: "mix-{row.exercise.code()}", class: "space-y-1",
                                    div { class: "flex items-center justify-between gap-2 text-xs",
                                        div { class: "flex items-center gap-2 min-w-0",
                                            span { class: "w-2 h-2 rounded-full shrink-0 {dot_cls}" }
                                            span { class: "font-medium text-foreground truncate", "{row.exercise.hashtag()}" }
                                            span { class: "text-[11px] text-muted-foreground",
                                                "({row.recent_4w_workouts})"
                                            }
                                        }
                                        div { class: "flex items-center gap-2 shrink-0 tabular-nums",
                                            span { class: "font-semibold text-foreground", "{row.recent_4w_minutes}m" }
                                            if let Some(delta) = row.delta_pct {
                                                span {
                                                    class: if delta >= 0 {
                                                        "text-[10px] font-semibold px-1.5 py-0.5 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400"
                                                    } else {
                                                        "text-[10px] font-semibold px-1.5 py-0.5 rounded-full bg-rose-500/12 text-rose-600 dark:text-rose-400"
                                                    },
                                                    if delta >= 0 { "+{delta}%" } else { "{delta}%" }
                                                }
                                            }
                                        }
                                    }
                                    div { class: "h-1.5 w-full rounded-full bg-muted/70 overflow-hidden",
                                        div {
                                            class: "h-full rounded-full {dot_cls}",
                                            style: "width: {bar_pct.max(4)}%;",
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

/// Personal Records Grid (26-week horizon) with `"New"` badge for PRs set this week.
#[component]
pub fn PersonalRecordsCard(records: Vec<PersonalRecord>, units_pref: WorkoutUnits) -> Element {
    let nav = use_navigator();

    rsx! {
        section { class: "bg-card border border-border/60 rounded-2xl p-4 sm:p-5 space-y-3",
            div { class: "flex items-center gap-2",
                AwardIcon { class: "w-4 h-4 text-amber-500".to_string() }
                h2 { class: "text-sm font-bold text-foreground", "Personal Records (26w)" }
            }

            if records.is_empty() {
                p { class: "text-xs text-muted-foreground py-4 text-center",
                    "Your longest sessions, distances, climbs, and fastest paces will appear here automatically."
                }
            } else {
                div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-2.5",
                    for pr in records.iter() {
                        {
                            let val_label = format_pr_value(pr, units_pref);
                            let when = format_relative_time_or(pr.timestamp_secs, "recently");
                            let eid_opt = pr.nostr_event_id.clone();
                            let clickable = eid_opt.is_some();
                            rsx! {
                                div {
                                    key: "pr-{pr.kind.title()}",
                                    class: if clickable {
                                        "p-3 rounded-xl bg-muted/40 border border-border/60 hover:border-border hover:bg-muted/60 transition cursor-pointer space-y-1"
                                    } else {
                                        "p-3 rounded-xl bg-muted/40 border border-border/60 space-y-1"
                                    },
                                    onclick: move |_| {
                                        if let Some(ref eid) = eid_opt {
                                            nav.push(Route::AddressViewer {
                                                address: note_route_id(eid, None),
                                            });
                                        }
                                    },
                                    div { class: "flex items-center justify-between gap-2",
                                        span { class: "text-[11px] font-medium text-muted-foreground truncate",
                                            "{pr.kind.title()}"
                                        }
                                        if pr.is_new_this_week {
                                            span { class: "px-1.5 py-0.5 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-400 text-[10px] font-bold uppercase tracking-wide shrink-0",
                                                "New"
                                            }
                                        }
                                    }
                                    p { class: "text-lg font-bold text-foreground tabular-nums", "{val_label}" }
                                    p { class: "text-[11px] text-muted-foreground truncate",
                                        if let Some(ex) = pr.exercise {
                                            "{ex.hashtag()} · {when}"
                                        } else {
                                            "{when}"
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

fn format_pr_value(pr: &PersonalRecord, u: WorkoutUnits) -> String {
    match pr.kind {
        PersonalRecordKind::LongestDistance => {
            let (v, unit) = units::format_distance_parts(pr.raw_value, u);
            format!("{v} {unit}")
        }
        PersonalRecordKind::LongestDuration => format_duration_time(pr.duration_seconds),
        PersonalRecordKind::FastestRunPace => {
            if let Some(dist_m) = pr.distance_meters {
                units::pace_label(pr.duration_seconds, dist_m, u)
            } else {
                format!("{:.0}s/km", pr.raw_value)
            }
        }
        PersonalRecordKind::FastestRideSpeed => {
            if let Some(dist_m) = pr.distance_meters {
                units::speed_label(pr.duration_seconds, dist_m, u)
            } else {
                format!("{:.1} km/h", pr.raw_value)
            }
        }
        PersonalRecordKind::HighestElevation => units::format_elevation(pr.raw_value, u),
        PersonalRecordKind::HighestVolume => units::format_weight_kg(pr.raw_value, u),
    }
}

/// Recent Training Log unifying Nostr `kind:1301` and Android Health Connect entries.
#[component]
pub fn RecentTrainingLog(entries: Vec<TrainingEntry>, units_pref: WorkoutUnits) -> Element {
    let nav = use_navigator();

    rsx! {
        section { class: "bg-card border border-border/60 rounded-2xl p-4 sm:p-5 space-y-3",
            div { class: "flex items-center justify-between gap-2",
                div { class: "flex items-center gap-2",
                    HeartPulseIcon { class: "w-4 h-4 text-rose-500".to_string() }
                    h2 { class: "text-sm font-bold text-foreground", "Recent Training Log" }
                }
                Link {
                    to: Route::WorkoutNew {},
                    class: "inline-flex items-center gap-1 text-xs font-medium text-blue-600 dark:text-blue-400 hover:underline",
                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                    span { "Log Workout" }
                }
            }

            if entries.is_empty() {
                div { class: "py-8 text-center text-xs text-muted-foreground space-y-2",
                    p { "No personal workouts recorded in the last 26 weeks." }
                    p { "Log a workout to populate your goals, streaks, and personal records." }
                }
            } else {
                div { class: "divide-y divide-border/50",
                    for entry in entries.iter().take(15) {
                        {
                            let title = entry
                                .title
                                .clone()
                                .or_else(|| entry.exercise.map(|e| e.hashtag().to_string()))
                                .unwrap_or_else(|| "Workout".to_string());
                            let when = format_relative_time_or(entry.timestamp_secs, "recently");
                            let dur = (entry.duration_seconds > 0)
                                .then(|| format_duration_time(entry.duration_seconds));
                            let dist = entry.distance_meters.map(|m| {
                                let (v, u) = units::format_distance_parts(m, units_pref);
                                format!("{v} {u}")
                            });
                            let (source_lbl, is_hc) = match &entry.source {
                                TrainingSource::Nostr { .. } => ("Nostr".to_string(), false),
                                TrainingSource::HealthConnect { app, .. } => {
                                    (if app.is_empty() { "Health Connect".to_string() } else { app.clone() }, true)
                                }
                            };
                            let eid_opt = entry.nostr_event_id().map(str::to_string);
                            rsx! {
                                div {
                                    key: "log-{entry.id}",
                                    class: "py-2.5 flex items-center justify-between gap-3 hover:bg-muted/35 px-2 -mx-2 rounded-xl transition cursor-pointer",
                                    onclick: move |_| {
                                        if let Some(ref eid) = eid_opt {
                                            nav.push(Route::AddressViewer {
                                                address: note_route_id(eid, None),
                                            });
                                        } else {
                                            nav.push(Route::WorkoutNew {});
                                        }
                                    },
                                    div { class: "flex items-center gap-2.5 min-w-0",
                                        div { class: "w-8 h-8 rounded-xl bg-primary/10 text-primary flex items-center justify-center shrink-0",
                                            ExerciseTypeIcon {
                                                exercise_type: entry.exercise,
                                                class: "w-4 h-4".to_string(),
                                            }
                                        }
                                        div { class: "min-w-0",
                                            p { class: "text-xs font-semibold text-foreground truncate", "{title}" }
                                            p { class: "text-[11px] text-muted-foreground truncate",
                                                "{when}"
                                                if let Some(ref d) = dist { " · {d}" }
                                                if let Some(ref t) = dur { " · {t}" }
                                            }
                                        }
                                    }
                                    span {
                                        class: if is_hc {
                                            "px-2 py-0.5 rounded-full bg-rose-500/12 text-rose-600 dark:text-rose-400 text-[10px] font-medium shrink-0"
                                        } else {
                                            "px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[10px] font-medium shrink-0"
                                        },
                                        "{source_lbl}"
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

/// Accessible modal for editing weekly fitness goals (encrypted NIP-78 sync).
#[component]
pub fn FitnessGoalsModal(
    initial: FitnessGoals,
    units_pref: WorkoutUnits,
    on_close: EventHandler<()>,
) -> Element {
    let toast = consume_toast();
    let open = use_signal(|| true);
    let mut active_minutes = use_signal(|| initial.weekly_active_minutes.to_string());
    let mut workouts = use_signal(|| initial.weekly_workouts.to_string());
    let mut active_days = use_signal(|| initial.weekly_active_days.to_string());
    let mut week_starts_monday = use_signal(|| initial.week_starts_monday);

    let mut enable_dist = use_signal(|| initial.distance_goal.is_some());
    let mut dist_exercise = use_signal(|| {
        initial
            .distance_goal
            .as_ref()
            .map(|d| d.exercise)
            .unwrap_or(ExerciseType::Running)
    });
    let mut dist_amount = use_signal(|| {
        initial
            .distance_goal
            .as_ref()
            .map(|d| match units_pref {
                WorkoutUnits::Metric => format!("{:.1}", f64::from(d.weekly_meters) / 1000.0),
                WorkoutUnits::Imperial => {
                    format!("{:.1}", f64::from(d.weekly_meters) / METERS_PER_MILE)
                }
            })
            .unwrap_or_else(|| "20".to_string())
    });

    let dist_unit_label = match units_pref {
        WorkoutUnits::Metric => "km / week",
        WorkoutUnits::Imperial => "mi / week",
    };

    rsx! {
        Modal {
            open,
            title: Some("Weekly Fitness Goals".to_string()),
            on_close: move |_| on_close.call(()),
            div { class: "p-5 space-y-4 max-w-md w-full",
                p { class: "text-xs text-muted-foreground leading-relaxed",
                    "Goals are encrypted to yourself via NIP-44 inside your private preferences and never published publicly."
                }

                // Quick WHO / Athlete presets
                div { class: "flex flex-wrap gap-1.5",
                    for (label, mins, wk, days) in [
                        ("WHO Standard (150m)", 150u32, 3u32, 3u32),
                        ("Active (240m)", 240, 4, 4),
                        ("Endurance (360m)", 360, 5, 5),
                    ] {
                        button {
                            key: "preset-{label}",
                            r#type: "button",
                            class: "px-2.5 py-1 rounded-full bg-muted/70 hover:bg-accent text-[11px] font-medium text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                active_minutes.set(mins.to_string());
                                workouts.set(wk.to_string());
                                active_days.set(days.to_string());
                            },
                            "{label}"
                        }
                    }
                }

                div { class: "grid grid-cols-3 gap-2.5",
                    div { class: "space-y-1",
                        label { class: "text-xs font-medium text-foreground", "Minutes / wk" }
                        input {
                            r#type: "number",
                            min: "15",
                            max: "2000",
                            class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            value: "{active_minutes}",
                            oninput: move |e| active_minutes.set(e.value()),
                        }
                    }
                    div { class: "space-y-1",
                        label { class: "text-xs font-medium text-foreground", "Workouts / wk" }
                        input {
                            r#type: "number",
                            min: "1",
                            max: "21",
                            class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            value: "{workouts}",
                            oninput: move |e| workouts.set(e.value()),
                        }
                    }
                    div { class: "space-y-1",
                        label { class: "text-xs font-medium text-foreground", "Active days" }
                        input {
                            r#type: "number",
                            min: "1",
                            max: "7",
                            class: "w-full px-3 py-2 text-sm rounded-xl border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            value: "{active_days}",
                            oninput: move |e| active_days.set(e.value()),
                        }
                    }
                }

                // Optional distance goal
                div { class: "p-3 rounded-xl bg-muted/40 border border-border/60 space-y-2.5",
                    div { class: "flex items-center justify-between",
                        span { class: "text-xs font-semibold text-foreground", "Optional Distance Goal" }
                        button {
                            r#type: "button",
                            class: if *enable_dist.read() {
                                "px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-blue-500 text-white cursor-pointer"
                            } else {
                                "px-2.5 py-0.5 rounded-full text-[11px] font-semibold bg-muted text-muted-foreground cursor-pointer"
                            },
                            onclick: move |_| enable_dist.toggle(),
                            if *enable_dist.read() { "Enabled" } else { "Off" }
                        }
                    }
                    if *enable_dist.read() {
                        div { class: "flex items-center gap-2",
                            select {
                                class: "px-2.5 py-1.5 text-xs rounded-lg border border-border bg-background",
                                value: "{dist_exercise.read().code()}",
                                onchange: move |e| {
                                    if let Some(ex) = ExerciseType::parse(&e.value()) {
                                        dist_exercise.set(ex);
                                    }
                                },
                                for ex in [
                                    ExerciseType::Running,
                                    ExerciseType::Cycling,
                                    ExerciseType::Walking,
                                    ExerciseType::Hiking,
                                    ExerciseType::Swimming,
                                    ExerciseType::Rowing,
                                ] {
                                    option { key: "{ex.code()}", value: "{ex.code()}", "{ex.hashtag()}" }
                                }
                            }
                            input {
                                r#type: "number",
                                step: "0.5",
                                min: "1",
                                class: "flex-1 px-2.5 py-1.5 text-xs rounded-lg border border-border bg-background",
                                value: "{dist_amount}",
                                oninput: move |e| dist_amount.set(e.value()),
                            }
                            span { class: "text-xs text-muted-foreground shrink-0", "{dist_unit_label}" }
                        }
                    }
                }

                // Week start preference
                div { class: "flex items-center justify-between text-xs",
                    span { class: "font-medium text-foreground", "Week starts on" }
                    div { class: "inline-flex p-0.5 rounded-full bg-muted/70 border border-border/60",
                        button {
                            r#type: "button",
                            class: if *week_starts_monday.read() {
                                "px-3 py-1 rounded-full bg-background text-foreground font-semibold shadow-2xs cursor-pointer"
                            } else {
                                "px-3 py-1 rounded-full text-muted-foreground cursor-pointer"
                            },
                            onclick: move |_| week_starts_monday.set(true),
                            "Monday"
                        }
                        button {
                            r#type: "button",
                            class: if !*week_starts_monday.read() {
                                "px-3 py-1 rounded-full bg-background text-foreground font-semibold shadow-2xs cursor-pointer"
                            } else {
                                "px-3 py-1 rounded-full text-muted-foreground cursor-pointer"
                            },
                            onclick: move |_| week_starts_monday.set(false),
                            "Sunday"
                        }
                    }
                }

                div { class: "flex justify-end gap-2 pt-2",
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 rounded-xl border border-border text-xs font-medium hover:bg-accent transition cursor-pointer",
                        onclick: move |_| on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-medium transition cursor-pointer",
                        onclick: move |_| {
                            let mins = active_minutes.peek().trim().parse::<u32>().unwrap_or(150).clamp(15, 2000);
                            let wk = workouts.peek().trim().parse::<u32>().unwrap_or(4).clamp(1, 21);
                            let days = active_days.peek().trim().parse::<u32>().unwrap_or(4).clamp(1, 7);
                            let distance_goal = if *enable_dist.peek() {
                                dist_amount
                                    .peek()
                                    .trim()
                                    .parse::<f64>()
                                    .ok()
                                    .filter(|v| *v > 0.0)
                                    .map(|v| {
                                        let meters = match units_pref {
                                            WorkoutUnits::Metric => (v * 1000.0).round() as u32,
                                            WorkoutUnits::Imperial => (v * METERS_PER_MILE).round() as u32,
                                        };
                                        DistanceGoal {
                                            exercise: *dist_exercise.peek(),
                                            weekly_meters: meters.max(500),
                                        }
                                    })
                            } else {
                                None
                            };
                            let updated = FitnessGoals {
                                weekly_active_minutes: mins,
                                weekly_workouts: wk,
                                weekly_active_days: days,
                                distance_goal,
                                week_starts_monday: *week_starts_monday.peek(),
                            };
                            fitness_store::update_fitness_goals(updated);
                            toast.success(
                                "Fitness goals saved".to_string(),
                                ToastOptions::new().duration(Duration::from_secs(2)),
                            );
                            on_close.call(());
                        },
                        "Save Goals"
                    }
                }
            }
        }
    }
}
