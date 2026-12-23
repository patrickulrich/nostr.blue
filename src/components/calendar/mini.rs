//! Mini Calendar Component
//!
//! Compact sidebar navigation calendar respecting `CalendarSettings.week_starts_on`
//! (Monday default) and local timezone today highlighting.

use crate::components::icons::{ChevronLeftAlt2Icon, ChevronRightAltIcon};
use crate::stores::settings_store::{AppSettingsStoreExt, SETTINGS};
use crate::utils::calendar_time;
use crate::utils::date_helpers::{get_day_number, get_month_from_date};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use std::collections::HashSet;

/// Props for MiniCalendar
#[derive(Props, Clone, PartialEq)]
pub struct MiniCalendarProps {
    /// Currently selected date (`YYYY-MM-DD`)
    pub selected_date: String,
    /// Dates that have events (multi-day inclusive)
    #[props(default)]
    pub event_dates: HashSet<String>,
    /// Callback when a date is selected
    #[props(default)]
    pub on_date_select: Option<EventHandler<String>>,
    /// Callback when month changes
    #[props(default)]
    pub on_month_change: Option<EventHandler<String>>,
}

/// Mini calendar for sidebar
#[component]
pub fn MiniCalendar(props: MiniCalendarProps) -> Element {
    let week_start = SETTINGS.resolve().calendar().read().week_starts_on;
    let selected_date_for_effect = props.selected_date.clone();
    let selected_date_for_highlight = props.selected_date.clone();
    let event_dates = props.event_dates.clone();
    let on_date_select_handler = props.on_date_select;
    let mut display_date = use_signal(|| props.selected_date.clone());
    use_effect(use_reactive!(|selected_date_for_effect| {
        display_date.set(selected_date_for_effect.clone());
    }));

    let today = calendar_time::today_local_date(crate::platform::timestamp::now_secs());
    let month_dates = use_memo(move || {
        let ws = SETTINGS.resolve().calendar().read().week_starts_on;
        calendar_time::month_grid_dates(&display_date.read(), ws)
    });
    let month_info = use_memo(move || {
        let date = display_date.read();
        let parts: Vec<&str> = date.split('-').collect();
        if parts.len() >= 2 {
            let year: i32 = parts[0].parse().unwrap_or(2025);
            let month: u32 = parts[1].parse().unwrap_or(1);
            (year, month)
        } else {
            (2025, 1)
        }
    });
    let (year, month) = *month_info.read();
    let current_month = month;
    const MONTH_NAMES: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let month_name = MONTH_NAMES
        .get((month.saturating_sub(1)) as usize)
        .unwrap_or(&"");
    let day_headers = week_start.narrow_labels();

    let go_prev_month = {
        let on_month_change = props.on_month_change;
        move |_| {
            let (y, m) = *month_info.read();
            let (new_year, new_month) = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
            let new_date = format!("{:04}-{:02}-01", new_year, new_month);
            display_date.set(new_date.clone());
            if let Some(handler) = &on_month_change {
                handler.call(new_date);
            }
        }
    };
    let go_next_month = {
        let on_month_change = props.on_month_change;
        move |_| {
            let (y, m) = *month_info.read();
            let (new_year, new_month) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
            let new_date = format!("{:04}-{:02}-01", new_year, new_month);
            display_date.set(new_date.clone());
            if let Some(handler) = &on_month_change {
                handler.call(new_date);
            }
        }
    };
    let go_today = {
        let on_date_select = props.on_date_select;
        move |_| {
            let today_str =
                calendar_time::today_local_date(crate::platform::timestamp::now_secs());
            display_date.set(today_str.clone());
            if let Some(handler) = &on_date_select {
                handler.call(today_str);
            }
        }
    };

    rsx! {
        div { class: "mini-calendar bg-card rounded-xl border border-border p-3",
            div { class: "flex items-center justify-between mb-2.5",
                button {
                    r#type: "button",
                    class: "p-1 hover:bg-accent rounded transition",
                    aria_label: "Previous month",
                    onclick: go_prev_month,
                    ChevronLeftAlt2Icon { class: "w-4 h-4".to_string() }
                }
                button {
                    r#type: "button",
                    class: "text-sm font-semibold hover:bg-accent px-2 py-1 rounded transition",
                    onclick: go_today,
                    "{month_name} {year}"
                }
                button {
                    r#type: "button",
                    class: "p-1 hover:bg-accent rounded transition",
                    aria_label: "Next month",
                    onclick: go_next_month,
                    ChevronRightAltIcon { class: "w-4 h-4".to_string() }
                }
            }
            div { class: "grid grid-cols-7 mb-1",
                for (i, day) in day_headers.iter().enumerate() {
                    div {
                        key: "hdr-{i}",
                        class: "text-center text-[11px] text-muted-foreground font-medium",
                        "{day}"
                    }
                }
            }
            div { class: "grid grid-cols-7 gap-0.5",
                for date in month_dates.read().iter() {
                    {
                        let is_today = *date == today;
                        let is_selected = *date == selected_date_for_highlight;
                        let is_other_month = get_month_from_date(date) != current_month;
                        let has_events = event_dates.contains(date);
                        let day_num = get_day_number(date);
                        rsx! {
                            button {
                                key: "{date}",
                                r#type: "button",
                                class: format!(
                                    "w-7 h-7 text-xs rounded-full flex items-center justify-center relative transition mx-auto {}",
                                    if is_selected {
                                        "bg-primary text-primary-foreground font-semibold"
                                    } else if is_today {
                                        "bg-primary/15 text-primary font-bold"
                                    } else if is_other_month {
                                        "text-muted-foreground/45 hover:bg-accent/50"
                                    } else {
                                        "hover:bg-accent text-foreground"
                                    },
                                ),
                                onclick: {
                                    let date = date.clone();
                                    let handler = on_date_select_handler;
                                    move |_| {
                                        if let Some(h) = &handler {
                                            h.call(date.clone());
                                        }
                                    }
                                },
                                "{day_num}"
                                if has_events && !is_selected {
                                    div { class: "absolute bottom-0.5 w-1 h-1 bg-primary rounded-full" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Skeleton loader
#[component]
pub fn MiniCalendarSkeleton() -> Element {
    rsx! {
        div { class: "animate-pulse bg-card rounded-xl border border-border p-3",
            div { class: "h-6 bg-muted rounded mb-3" }
            div { class: "grid grid-cols-7 gap-1",
                for _ in 0..42 {
                    div { class: "w-7 h-7 bg-muted rounded-full mx-auto" }
                }
            }
        }
    }
}
