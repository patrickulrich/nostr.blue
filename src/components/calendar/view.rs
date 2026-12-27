//! Calendar View Component
//!
//! Displays events in Day, Week (default), Month (with multi-day spanning bars),
//! and Agenda views. All dates and times use pure-Rust `calendar_time` in the
//! user's local timezone, honoring `CalendarSettings` (`week_starts_on` Monday
//! default, `use_24h_time` 12h default).

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{ClockOutlineIcon, LockIcon, MapPinOutlineAltIcon, VideoCameraAltIcon};
use crate::stores::calendar_store::{
    compute_month_grid_bars, EventSource, MonthGridBar, UnifiedEvent,
};
use crate::stores::settings_store::{AppSettingsStoreExt, CalendarViewPref, SETTINGS};
use crate::utils::calendar_time::{self, WeekStart};
use crate::utils::date_helpers::{get_day_number, get_month_from_date};
use chrono::{NaiveDate, Timelike};
use dioxus::prelude::*;
use dioxus::signals::ReadableExt;
use std::collections::{BTreeMap, HashMap};

const HOUR_HEIGHT_PX: f32 = 60.0;
const MIN_EVENT_HEIGHT_PX: f32 = 26.0;

/// Calendar view mode
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CalendarViewMode {
    Day,
    #[default]
    Week,
    Month,
    Agenda,
}

impl CalendarViewMode {
    pub fn from_pref(pref: CalendarViewPref) -> Self {
        match pref {
            CalendarViewPref::Day => Self::Day,
            CalendarViewPref::Week => Self::Week,
            CalendarViewPref::Month => Self::Month,
            CalendarViewPref::Agenda => Self::Agenda,
        }
    }

    pub fn to_pref(self) -> CalendarViewPref {
        match self {
            Self::Day => CalendarViewPref::Day,
            Self::Week => CalendarViewPref::Week,
            Self::Month => CalendarViewPref::Month,
            Self::Agenda => CalendarViewPref::Agenda,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Day => "Day",
            Self::Week => "Week",
            Self::Month => "Month",
            Self::Agenda => "Agenda",
        }
    }
}

/// Position data for timed event rendering
#[derive(Clone, Debug, PartialEq)]
struct EventPosition {
    top: f32,
    height: f32,
    left: f32,
    width: f32,
}

/// Event with calculated vertical/column placement
#[derive(Clone, Debug, PartialEq)]
struct PositionedEvent {
    event: UnifiedEvent,
    position: EventPosition,
}

/// Props for CalendarView
#[derive(Props, Clone, PartialEq)]
pub struct CalendarViewProps {
    pub events: Vec<UnifiedEvent>,
    pub selected_date: String,
    #[props(default = CalendarViewMode::Week)]
    pub view_mode: CalendarViewMode,
    /// Optional per-coordinate color override (e.g., from subscribed calendars or source layers).
    #[props(default)]
    pub color_overrides: HashMap<String, String>,
    #[props(default)]
    pub on_date_select: Option<EventHandler<String>>,
    #[props(default)]
    pub on_event_click: Option<EventHandler<UnifiedEvent>>,
    /// Fired when clicking an empty time slot (`(date_yyyy_mm_dd, time_hh_mm)`).
    #[props(default)]
    pub on_slot_click: Option<EventHandler<(String, String)>>,
}

#[component]
pub fn CalendarView(props: CalendarViewProps) -> Element {
    let settings = SETTINGS.resolve().calendar().read().clone();
    let week_start = settings.week_starts_on;
    let use_24h = settings.use_24h_time;

    match props.view_mode {
        CalendarViewMode::Day => rsx! {
            DayView {
                events: props.events.clone(),
                date: props.selected_date.clone(),
                use_24h,
                color_overrides: props.color_overrides.clone(),
                on_event_click: props.on_event_click,
                on_slot_click: props.on_slot_click,
            }
        },
        CalendarViewMode::Week => rsx! {
            WeekView {
                events: props.events.clone(),
                selected_date: props.selected_date.clone(),
                week_start,
                use_24h,
                color_overrides: props.color_overrides.clone(),
                on_date_select: props.on_date_select,
                on_event_click: props.on_event_click,
                on_slot_click: props.on_slot_click,
            }
        },
        CalendarViewMode::Month => rsx! {
            MonthView {
                events: props.events.clone(),
                selected_date: props.selected_date.clone(),
                week_start,
                use_24h,
                color_overrides: props.color_overrides.clone(),
                on_date_select: props.on_date_select,
                on_event_click: props.on_event_click,
            }
        },
        CalendarViewMode::Agenda => rsx! {
            AgendaView {
                events: props.events.clone(),
                selected_date: props.selected_date.clone(),
                use_24h,
                color_overrides: props.color_overrides.clone(),
                on_event_click: props.on_event_click,
            }
        },
    }
}

fn color_for_event(event: &UnifiedEvent, overrides: &HashMap<String, String>) -> String {
    if let Some(c) = overrides.get(event.coordinate()) {
        return c.clone();
    }
    if event.is_cancelled() {
        return "#6b7280".to_string();
    }
    match event.source() {
        EventSource::MarmotGroup { .. } => "#059669".to_string(),
        EventSource::Nip29Group { .. } => "#9333ea".to_string(),
        EventSource::ExternalIcs { .. } => {
            if let UnifiedEvent::Calendar(cal) = event
                && let Some(ref c) = cal.color
                && !c.trim().is_empty()
            {
                return c.clone();
            }
            "#0ea5e9".to_string()
        }
        _ => {
            if let UnifiedEvent::Calendar(cal) = event
                && let Some(ref c) = cal.color
                && !c.trim().is_empty()
            {
                return c.clone();
            }
            if event.is_livestream() {
                "#ef4444".to_string()
            } else if event.is_all_day() {
                "#3b82f6".to_string()
            } else {
                "#2563eb".to_string()
            }
        }
    }
}

fn current_local_minutes(now_secs: u64) -> Option<f32> {
    let dt = calendar_time::local_datetime_from_ts(now_secs)?;
    Some((dt.hour() * 60 + dt.minute()) as f32)
}

fn auto_scroll_grid_to_now(scroll_id: String, now_mins: f32) {
    spawn(async move {
        crate::platform::timer::sleep_ms(40).await;
        let target_px = ((now_mins / 60.0) * HOUR_HEIGHT_PX - 140.0).max(0.0);
        let id_json = serde_json::to_string(&scroll_id).unwrap_or_else(|_| "\"\"".to_string());
        let script = format!(
            "(() => {{ const el = document.getElementById({id_json}); if (el) {{ el.scrollTop = {target_px:.0}; }} return true; }})()"
        );
        let _ = document::eval(&script).await;
    });
}

#[derive(Props, Clone, PartialEq)]
struct DayViewProps {
    events: Vec<UnifiedEvent>,
    date: String,
    use_24h: bool,
    color_overrides: HashMap<String, String>,
    on_event_click: Option<EventHandler<UnifiedEvent>>,
    on_slot_click: Option<EventHandler<(String, String)>>,
}

#[component]
fn DayView(props: DayViewProps) -> Element {
    let now_secs = crate::platform::timestamp::now_secs();
    let today = calendar_time::today_local_date(now_secs);
    let is_today = props.date == today;
    let now_mins = current_local_minutes(now_secs);
    let scroll_id = use_hook(|| format!("nb-cal-day-scroll-{}", uuid::Uuid::new_v4()));

    let sid = scroll_id.clone();
    use_effect(move || {
        auto_scroll_grid_to_now(sid.clone(), now_mins.unwrap_or(480.0));
    });

    let day_events: Vec<UnifiedEvent> = props
        .events
        .iter()
        .filter(|e| e.local_day_keys().iter().any(|d| d == &props.date))
        .cloned()
        .collect();
    let all_day_events: Vec<&UnifiedEvent> = day_events.iter().filter(|e| e.is_all_day()).collect();
    let positioned = position_day_events(&day_events, &props.date);
    let day_header = format_day_header(&props.date);

    rsx! {
        div { class: "calendar-day-view h-full flex flex-col",
            div { class: "sticky top-0 z-10 bg-background border-b border-border px-4 py-2.5 flex items-center justify-between",
                h2 { class: "text-base sm:text-lg font-semibold", "{day_header}" }
                if is_today {
                    span { class: "px-2 py-0.5 rounded-full bg-primary/15 text-primary text-xs font-semibold",
                        "Today"
                    }
                }
            }
            if !all_day_events.is_empty() {
                div { class: "border-b border-border bg-muted/30 px-4 py-2 flex items-start gap-3",
                    span { class: "text-xs text-muted-foreground w-14 shrink-0 pt-1", "All day" }
                    div { class: "flex-1 flex flex-wrap gap-1.5",
                        for ev in all_day_events {
                            {
                                let bg = color_for_event(ev, &props.color_overrides);
                                let ev_clone = ev.clone();
                                let handler = props.on_event_click;
                                rsx! {
                                    button {
                                        key: "ad-{ev.coordinate()}",
                                        r#type: "button",
                                        class: if ev.is_cancelled() {
                                            "text-xs text-white rounded px-2 py-1 truncate max-w-xs line-through opacity-75"
                                        } else {
                                            "text-xs text-white rounded px-2 py-1 truncate max-w-xs hover:opacity-95 transition font-medium"
                                        },
                                        style: "background-color: {bg};",
                                        onclick: move |e| {
                                            e.stop_propagation();
                                            if let Some(h) = &handler {
                                                h.call(ev_clone.clone());
                                            }
                                        },
                                        "{ev.title()}"
                                    }
                                }
                            }
                        }
                    }
                }
            }
            div {
                id: "{scroll_id}",
                class: "flex-1 overflow-y-auto scrollbar-minimal",
                div {
                    class: "relative",
                    style: "height: {24.0 * HOUR_HEIGHT_PX}px;",
                    for hour in 0u32..24 {
                        {
                            let date_for_slot = props.date.clone();
                            let slot_handler = props.on_slot_click;
                            let time_label = calendar_time::format_time_of_day(hour, 0, props.use_24h);
                            rsx! {
                                div {
                                    key: "hour-{hour}",
                                    class: "absolute w-full border-t border-border/40 flex group",
                                    style: "top: {hour as f32 * HOUR_HEIGHT_PX}px; height: {HOUR_HEIGHT_PX}px;",
                                    div { class: "w-16 pr-2 pt-0.5 text-right text-[11px] text-muted-foreground shrink-0 select-none",
                                        "{time_label}"
                                    }
                                    div {
                                        class: "flex-1 border-l border-border/30 hover:bg-primary/5 cursor-pointer transition-colors",
                                        onclick: move |_| {
                                            if let Some(h) = &slot_handler {
                                                h.call((date_for_slot.clone(), format!("{hour:02}:00")));
                                            }
                                        },
                                    }
                                }
                            }
                        }
                    }
                    // Current-time red indicator line
                    if is_today {
                        if let Some(mins) = now_mins {
                            div {
                                class: "absolute left-14 right-0 z-20 pointer-events-none flex items-center",
                                style: "top: {(mins / 60.0) * HOUR_HEIGHT_PX}px;",
                                div { class: "w-2.5 h-2.5 rounded-full bg-red-500 -ml-1" }
                                div { class: "flex-1 h-0.5 bg-red-500" }
                            }
                        }
                    }
                    div { class: "absolute inset-0 left-16 pointer-events-none",
                        for pe in positioned.iter() {
                            {render_positioned_event(pe, props.use_24h, &props.color_overrides, props.on_event_click)}
                        }
                    }
                }
            }
        }
    }
}

#[derive(Props, Clone, PartialEq)]
struct WeekViewProps {
    events: Vec<UnifiedEvent>,
    selected_date: String,
    week_start: WeekStart,
    use_24h: bool,
    color_overrides: HashMap<String, String>,
    on_date_select: Option<EventHandler<String>>,
    on_event_click: Option<EventHandler<UnifiedEvent>>,
    on_slot_click: Option<EventHandler<(String, String)>>,
}

#[component]
fn WeekView(props: WeekViewProps) -> Element {
    let now_secs = crate::platform::timestamp::now_secs();
    let today = calendar_time::today_local_date(now_secs);
    let now_mins = current_local_minutes(now_secs);
    let scroll_id = use_hook(|| format!("nb-cal-week-scroll-{}", uuid::Uuid::new_v4()));

    let sid = scroll_id.clone();
    use_effect(move || {
        auto_scroll_grid_to_now(sid.clone(), now_mins.unwrap_or(480.0));
    });

    let week_dates = calendar_time::week_dates(&props.selected_date, props.week_start);
    let mut events_by_date: BTreeMap<String, Vec<UnifiedEvent>> = BTreeMap::new();
    for event in props.events.iter() {
        for day_key in event.local_day_keys() {
            if week_dates.iter().any(|w| w == &day_key) {
                events_by_date
                    .entry(day_key)
                    .or_default()
                    .push(event.clone());
            }
        }
    }

    let short_labels = props.week_start.short_labels();

    rsx! {
        div { class: "calendar-week-view h-full flex flex-col",
            // Day Headers Row
            div { class: "flex border-b border-border bg-background",
                div { class: "w-16 shrink-0" }
                for (idx, date) in week_dates.iter().enumerate() {
                    {
                        let is_today = *date == today;
                        let is_selected = *date == props.selected_date;
                        let date_click = date.clone();
                        let on_sel = props.on_date_select;
                        let wd = short_labels.get(idx).copied().unwrap_or("");
                        rsx! {
                            button {
                                key: "wh-{date}",
                                r#type: "button",
                                class: if is_today {
                                    "flex-1 text-center py-2 border-l border-border/60 bg-primary/10 hover:bg-primary/15 transition"
                                } else if is_selected {
                                    "flex-1 text-center py-2 border-l border-border/60 bg-accent/50 transition"
                                } else {
                                    "flex-1 text-center py-2 border-l border-border/60 hover:bg-accent/40 transition"
                                },
                                onclick: move |_| {
                                    if let Some(h) = &on_sel {
                                        h.call(date_click.clone());
                                    }
                                },
                                div { class: "text-[11px] font-medium text-muted-foreground uppercase",
                                    "{wd}"
                                }
                                div {
                                    class: if is_today {
                                        "text-base sm:text-lg font-bold text-primary"
                                    } else {
                                        "text-base sm:text-lg font-semibold text-foreground"
                                    },
                                    "{get_day_number(date)}"
                                }
                            }
                        }
                    }
                }
            }
            // All-day multi-day strip
            div { class: "flex border-b border-border bg-muted/25",
                div { class: "w-16 shrink-0 px-1.5 py-1.5 text-[11px] text-muted-foreground text-right",
                    "All day"
                }
                for date in week_dates.iter() {
                    div {
                        key: "allday-{date}",
                        class: "flex-1 min-h-[34px] border-l border-border/50 p-1 space-y-0.5 min-w-0",
                        {
                            let day_events = events_by_date.get(date).cloned().unwrap_or_default();
                            rsx! {
                                for event in day_events.iter().filter(|e| e.is_all_day()) {
                                    {
                                        let bg_color = color_for_event(event, &props.color_overrides);
                                        let ev_clone = event.clone();
                                        let handler = props.on_event_click;
                                        rsx! {
                                            button {
                                                key: "wa-{date}-{event.coordinate()}",
                                                r#type: "button",
                                                class: if event.is_cancelled() {
                                                    "w-full text-left text-[11px] text-white rounded px-1.5 py-0.5 truncate line-through opacity-75"
                                                } else {
                                                    "w-full text-left text-[11px] text-white rounded px-1.5 py-0.5 truncate hover:opacity-95 transition font-medium"
                                                },
                                                style: "background-color: {bg_color};",
                                                onclick: move |e| {
                                                    e.stop_propagation();
                                                    if let Some(h) = &handler {
                                                        h.call(ev_clone.clone());
                                                    }
                                                },
                                                "{event.title()}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            // Scrollable 24-hour grid
            div {
                id: "{scroll_id}",
                class: "flex-1 overflow-y-auto scrollbar-minimal",
                div {
                    class: "relative flex",
                    style: "height: {24.0 * HOUR_HEIGHT_PX}px;",
                    div { class: "w-16 shrink-0 relative",
                        for hour in 0u32..24 {
                            div {
                                key: "wtime-{hour}",
                                class: "absolute right-2 text-[11px] text-muted-foreground select-none",
                                style: "top: {hour as f32 * HOUR_HEIGHT_PX}px;",
                                "{calendar_time::format_time_of_day(hour, 0, props.use_24h)}"
                            }
                        }
                    }
                    for date in week_dates.iter() {
                        {
                            let is_today = *date == today;
                            let day_events = events_by_date.get(date).cloned().unwrap_or_default();
                            let positioned = position_day_events(&day_events, date);
                            rsx! {
                                div {
                                    key: "col-{date}",
                                    class: if is_today {
                                        "flex-1 relative border-l border-border/50 bg-primary/5 min-w-0"
                                    } else {
                                        "flex-1 relative border-l border-border/50 min-w-0"
                                    },
                                    for hour in 0u32..24 {
                                        {
                                            let d_slot = date.clone();
                                            let slot_cb = props.on_slot_click;
                                            rsx! {
                                                div {
                                                    key: "wl-{date}-{hour}",
                                                    class: "absolute w-full border-t border-border/30 hover:bg-primary/5 cursor-pointer transition-colors",
                                                    style: "top: {hour as f32 * HOUR_HEIGHT_PX}px; height: {HOUR_HEIGHT_PX}px;",
                                                    onclick: move |_| {
                                                        if let Some(h) = &slot_cb {
                                                            h.call((d_slot.clone(), format!("{hour:02}:00")));
                                                        }
                                                    },
                                                }
                                            }
                                        }
                                    }
                                    if is_today {
                                        if let Some(mins) = now_mins {
                                            div {
                                                class: "absolute left-0 right-0 z-20 pointer-events-none flex items-center",
                                                style: "top: {(mins / 60.0) * HOUR_HEIGHT_PX}px;",
                                                div { class: "w-2 h-2 rounded-full bg-red-500 -ml-1" }
                                                div { class: "flex-1 h-0.5 bg-red-500" }
                                            }
                                        }
                                    }
                                    for pe in positioned.iter() {
                                        {render_positioned_event(pe, props.use_24h, &props.color_overrides, props.on_event_click)}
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

#[derive(Props, Clone, PartialEq)]
struct MonthViewProps {
    events: Vec<UnifiedEvent>,
    selected_date: String,
    week_start: WeekStart,
    use_24h: bool,
    color_overrides: HashMap<String, String>,
    on_date_select: Option<EventHandler<String>>,
    on_event_click: Option<EventHandler<UnifiedEvent>>,
}

#[component]
fn MonthView(props: MonthViewProps) -> Element {
    let today = calendar_time::today_local_date(crate::platform::timestamp::now_secs());
    let current_month = get_month_from_date(&props.selected_date);
    let month_dates = calendar_time::month_grid_dates(&props.selected_date, props.week_start);
    let short_labels = props.week_start.short_labels();
    let weeks: Vec<&[String]> = month_dates.chunks(7).collect();

    rsx! {
        div { class: "calendar-month-view flex flex-col",
            div { class: "grid grid-cols-7 border-b border-border bg-muted/20",
                for day in short_labels.iter() {
                    div {
                        key: "mh-{day}",
                        class: "py-2 text-center text-xs font-semibold text-muted-foreground uppercase",
                        "{day}"
                    }
                }
            }
            for (week_idx, week) in weeks.iter().enumerate() {
                {
                    let bars: Vec<MonthGridBar> = compute_month_grid_bars(week, &props.events);
                    let visible_bars: Vec<&MonthGridBar> = bars.iter().filter(|b| b.lane < 3).collect();
                    let max_lane = visible_bars.iter().map(|b| b.lane + 1).max().unwrap_or(0);
                    // Count hidden overflow per column
                    let mut overflow_by_col = [0usize; 7];
                    for b in bars.iter().filter(|b| b.lane >= 3) {
                        for cell in overflow_by_col
                            .iter_mut()
                            .take((b.start_col + b.span).min(7))
                            .skip(b.start_col)
                        {
                            *cell += 1;
                        }
                    }
                    let row_min_h = 92 + (max_lane.saturating_sub(2) * 22);
                    rsx! {
                        div {
                            key: "mw-{week_idx}",
                            class: "relative border-b border-border",
                            style: "min-height: {row_min_h}px;",
                            // Background 7-day cell grid
                            div { class: "grid grid-cols-7 h-full",
                                for (col_idx, date) in week.iter().enumerate() {
                                    {
                                        let is_today = *date == today;
                                        let is_selected = *date == props.selected_date;
                                        let is_other_month = get_month_from_date(date) != current_month;
                                        let date_click = date.clone();
                                        let on_sel = props.on_date_select;
                                        let overflow = overflow_by_col[col_idx];
                                        rsx! {
                                            div {
                                                key: "mc-{date}",
                                                class: format!(
                                                    "border-r border-border/60 last:border-r-0 p-1.5 cursor-pointer hover:bg-accent/40 transition flex flex-col justify-between {}",
                                                    if is_selected {
                                                        "bg-primary/5"
                                                    } else if is_other_month {
                                                        "bg-muted/25"
                                                    } else {
                                                        ""
                                                    }
                                                ),
                                                style: "min-height: {row_min_h}px;",
                                                onclick: move |_| {
                                                    if let Some(h) = &on_sel {
                                                        h.call(date_click.clone());
                                                    }
                                                },
                                                div {
                                                    class: format!(
                                                        "inline-flex items-center justify-center w-6 h-6 text-xs font-medium {}",
                                                        if is_today {
                                                            "bg-primary text-primary-foreground rounded-full font-bold"
                                                        } else if is_other_month {
                                                            "text-muted-foreground/50"
                                                        } else {
                                                            "text-foreground"
                                                        }
                                                    ),
                                                    "{get_day_number(date)}"
                                                }
                                                if overflow > 0 {
                                                    div { class: "text-[10px] font-medium text-muted-foreground pt-1",
                                                        "+{overflow} more"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            // Multi-day spanning bar overlay
                            if !visible_bars.is_empty() {
                                div { class: "absolute left-0 right-0 top-8 pointer-events-none",
                                    for bar in visible_bars {
                                        {
                                            let left_pct = (bar.start_col as f32 / 7.0) * 100.0;
                                            let width_pct = (bar.span as f32 / 7.0) * 100.0;
                                            let top_px = bar.lane * 22;
                                            let bg = color_for_event(&bar.event, &props.color_overrides);
                                            let round_l = if bar.continues_before { "rounded-l-none" } else { "rounded-l" };
                                            let round_r = if bar.continues_after { "rounded-r-none" } else { "rounded-r" };
                                            let ev_clone = bar.event.clone();
                                            let handler = props.on_event_click;
                                            let label = format_month_bar_label(&bar.event, props.use_24h);
                                            rsx! {
                                                button {
                                                    key: "mb-{week_idx}-{bar.lane}-{bar.event.coordinate()}",
                                                    r#type: "button",
                                                    class: format!(
                                                        "pointer-events-auto absolute h-5 px-1.5 text-[11px] text-white font-medium truncate text-left hover:brightness-110 transition {round_l} {round_r} {}",
                                                        if bar.event.is_cancelled() { "line-through opacity-70" } else { "" }
                                                    ),
                                                    style: "left: calc({left_pct:.4}% + 2px); width: calc({width_pct:.4}% - 4px); top: {top_px}px; background-color: {bg};",
                                                    onclick: move |e| {
                                                        e.stop_propagation();
                                                        if let Some(h) = &handler {
                                                            h.call(ev_clone.clone());
                                                        }
                                                    },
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
    }
}

#[derive(Props, Clone, PartialEq)]
struct AgendaViewProps {
    events: Vec<UnifiedEvent>,
    selected_date: String,
    use_24h: bool,
    color_overrides: HashMap<String, String>,
    on_event_click: Option<EventHandler<UnifiedEvent>>,
}

#[component]
fn AgendaView(props: AgendaViewProps) -> Element {
    let mut by_day: BTreeMap<String, Vec<UnifiedEvent>> = BTreeMap::new();
    for ev in props.events.iter() {
        let day_keys = ev.local_day_keys();
        if let Some(first_day) = day_keys
            .iter()
            .find(|d| d.as_str() >= props.selected_date.as_str())
            .or_else(|| day_keys.first())
            && first_day.as_str() >= props.selected_date.as_str()
        {
            by_day.entry(first_day.clone()).or_default().push(ev.clone());
        }
    }
    for list in by_day.values_mut() {
        list.sort_compact_by_key(|e| (if e.is_all_day() { 0 } else { 1 }, e.start_timestamp()));
    }

    if by_day.is_empty() {
        return rsx! {
            div { class: "p-12 text-center text-muted-foreground text-sm",
                "No scheduled events from {props.selected_date} onward."
            }
        };
    }

    let today = calendar_time::today_local_date(crate::platform::timestamp::now_secs());

    rsx! {
        div { class: "p-4 max-w-3xl mx-auto space-y-5",
            for (day, day_events) in by_day.iter() {
                {
                    let is_today = *day == today;
                    let header = format_day_header(day);
                    rsx! {
                        div { key: "ag-{day}", class: "space-y-2",
                            div { class: "flex items-center gap-2 pb-1 border-b border-border",
                                h3 {
                                    class: if is_today {
                                        "text-sm font-bold text-primary"
                                    } else {
                                        "text-sm font-semibold text-foreground"
                                    },
                                    "{header}"
                                }
                                if is_today {
                                    span { class: "px-2 py-0.5 rounded-full bg-primary/15 text-primary text-[10px] font-bold uppercase",
                                        "Today"
                                    }
                                }
                            }
                            div { class: "space-y-1.5",
                                for ev in day_events.iter() {
                                    {
                                        let bg = color_for_event(ev, &props.color_overrides);
                                        let ev_clone = ev.clone();
                                        let handler = props.on_event_click;
                                        let time_str = match ev {
                                            UnifiedEvent::Calendar(c) => {
                                                calendar_time::format_event_range_local(&c.start, c.end.as_ref(), props.use_24h)
                                            }
                                            UnifiedEvent::Live(_) => calendar_time::local_datetime_from_ts(ev.start_timestamp())
                                                .map(|dt| calendar_time::format_dt_time(&dt, props.use_24h))
                                                .unwrap_or_else(|| "Live".to_string()),
                                        };
                                        let is_marmot = matches!(ev.source(), EventSource::MarmotGroup { .. });
                                        rsx! {
                                            button {
                                                key: "agi-{day}-{ev.coordinate()}",
                                                r#type: "button",
                                                class: "w-full text-left flex items-start gap-3 p-3 rounded-xl border border-border bg-card hover:border-primary/40 hover:bg-accent/30 transition",
                                                onclick: move |_| {
                                                    if let Some(h) = &handler {
                                                        h.call(ev_clone.clone());
                                                    }
                                                },
                                                div {
                                                    class: "w-1 self-stretch rounded-full shrink-0",
                                                    style: "background-color: {bg};",
                                                }
                                                div { class: "flex-1 min-w-0 space-y-1",
                                                    div { class: "flex items-center gap-1.5 flex-wrap",
                                                        if is_marmot {
                                                            LockIcon { class: "w-3.5 h-3.5 text-emerald-600 shrink-0".to_string() }
                                                        }
                                                        span {
                                                            class: if ev.is_cancelled() {
                                                                "font-semibold text-sm text-muted-foreground line-through truncate"
                                                            } else {
                                                                "font-semibold text-sm text-foreground truncate"
                                                            },
                                                            "{ev.title()}"
                                                        }
                                                        if ev.is_cancelled() {
                                                            span { class: "px-1.5 py-0.5 rounded bg-destructive/15 text-destructive text-[10px] font-bold",
                                                                "Cancelled"
                                                            }
                                                        }
                                                    }
                                                    div { class: "flex items-center gap-3 text-xs text-muted-foreground flex-wrap",
                                                        span { class: "inline-flex items-center gap-1",
                                                            ClockOutlineIcon { class: "w-3.5 h-3.5".to_string() }
                                                            "{time_str}"
                                                        }
                                                        if let Some(loc) = ev.venue_name().or_else(|| ev.location()) {
                                                            span { class: "inline-flex items-center gap-1 truncate max-w-xs",
                                                                if ev.is_online() {
                                                                    VideoCameraAltIcon { class: "w-3.5 h-3.5 text-blue-500 shrink-0".to_string() }
                                                                } else {
                                                                    MapPinOutlineAltIcon { class: "w-3.5 h-3.5 text-emerald-500 shrink-0".to_string() }
                                                                }
                                                                "{loc}"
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
                }
            }
        }
    }
}

fn format_day_header(date_str: &str) -> String {
    NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
        .map(|d| d.format("%A, %B %-d, %Y").to_string())
        .unwrap_or_else(|_| date_str.to_string())
}

fn format_month_bar_label(event: &UnifiedEvent, use_24h: bool) -> String {
    if event.is_all_day() {
        return event.title().to_string();
    }
    let time_prefix = calendar_time::local_datetime_from_ts(event.start_timestamp())
        .map(|dt| calendar_time::format_dt_time(&dt, use_24h))
        .unwrap_or_default();
    if time_prefix.is_empty() {
        event.title().to_string()
    } else {
        format!("{time_prefix} {}", event.title())
    }
}

/// Position timed events for a given local day (`date_str`) with side-by-side overlap layout.
fn position_day_events(events: &[UnifiedEvent], date_str: &str) -> Vec<PositionedEvent> {
    let mut timed: Vec<UnifiedEvent> = events
        .iter()
        .filter(|e| !e.is_all_day())
        .cloned()
        .collect();
    if timed.is_empty() {
        return Vec::new();
    }
    timed.sort_compact_by_key(|e| e.start_timestamp());

    let day_start_ts = NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
        .ok()
        .and_then(calendar_time::local_midnight_ts);

    let mut raw: Vec<(UnifiedEvent, f32, f32)> = Vec::with_capacity(timed.len());
    for ev in timed {
        let s_ts = ev.start_timestamp();
        let e_ts = ev
            .end_timestamp()
            .filter(|&e| e > s_ts)
            .unwrap_or_else(|| s_ts.saturating_add(3600));

        let (start_mins, end_mins) = if let Some(d_start) = day_start_ts {
            let d_end = d_start.saturating_add(86400);
            let clipped_s = s_ts.max(d_start);
            let clipped_e = e_ts.min(d_end).max(clipped_s.saturating_add(1800));
            (
                (clipped_s.saturating_sub(d_start) as f32) / 60.0,
                (clipped_e.saturating_sub(d_start) as f32) / 60.0,
            )
        } else if let Some(dt) = calendar_time::local_datetime_from_ts(s_ts) {
            let sm = (dt.hour() * 60 + dt.minute()) as f32;
            let dur = ((e_ts.saturating_sub(s_ts)) as f32 / 60.0).clamp(30.0, 1440.0 - sm);
            (sm, (sm + dur).min(1440.0))
        } else {
            (540.0, 600.0)
        };
        let top = (start_mins / 60.0) * HOUR_HEIGHT_PX;
        let height = (((end_mins - start_mins) / 60.0) * HOUR_HEIGHT_PX).max(MIN_EVENT_HEIGHT_PX);
        raw.push((ev, top, top + height));
    }

    // Greedy interval column packing
    let mut columns: Vec<f32> = Vec::new();
    let mut assigned: Vec<(UnifiedEvent, f32, f32, usize)> = Vec::with_capacity(raw.len());
    for (ev, top, bottom) in raw {
        let col = columns
            .iter()
            .position(|&end_y| end_y <= top + 1.0)
            .unwrap_or_else(|| {
                columns.push(0.0);
                columns.len() - 1
            });
        columns[col] = bottom;
        assigned.push((ev, top, bottom, col));
    }

    let mut out = Vec::with_capacity(assigned.len());
    for (idx, (ev, top, bottom, col)) in assigned.iter().enumerate() {
        let mut max_col = *col;
        for (other_idx, (_, o_top, o_bot, o_col)) in assigned.iter().enumerate() {
            if other_idx != idx && *o_top < *bottom && *o_bot > *top {
                max_col = max_col.max(*o_col);
            }
        }
        let total_cols = (max_col + 1).max(1);
        let width = 100.0 / total_cols as f32;
        let left = (*col as f32) * width;
        out.push(PositionedEvent {
            event: ev.clone(),
            position: EventPosition {
                top: *top,
                height: (bottom - top).max(MIN_EVENT_HEIGHT_PX),
                left,
                width,
            },
        });
    }
    out
}

fn render_positioned_event(
    pe: &PositionedEvent,
    use_24h: bool,
    color_overrides: &HashMap<String, String>,
    on_event_click: Option<EventHandler<UnifiedEvent>>,
) -> Element {
    let ev = &pe.event;
    let pos = &pe.position;
    let bg = color_for_event(ev, color_overrides);
    let time_str = calendar_time::local_datetime_from_ts(ev.start_timestamp())
        .map(|dt| calendar_time::format_dt_time(&dt, use_24h))
        .unwrap_or_default();
    let ev_clone = ev.clone();
    let is_marmot = matches!(ev.source(), EventSource::MarmotGroup { .. });

    rsx! {
        button {
            key: "pe-{ev.coordinate()}-{pos.top as i32}",
            r#type: "button",
            class: if ev.is_cancelled() {
                "pointer-events-auto absolute rounded-md px-1.5 py-0.5 text-left text-white text-[11px] overflow-hidden shadow-xs border border-white/20 line-through opacity-75"
            } else {
                "pointer-events-auto absolute rounded-md px-1.5 py-0.5 text-left text-white text-[11px] overflow-hidden shadow-xs border border-white/20 hover:brightness-110 transition"
            },
            style: "top: {pos.top}px; height: {pos.height}px; left: calc({pos.left}% + 1px); width: calc({pos.width}% - 2px); background-color: {bg}; z-index: 10;",
            onclick: move |e| {
                e.stop_propagation();
                if let Some(h) = &on_event_click {
                    h.call(ev_clone.clone());
                }
            },
            div { class: "font-semibold truncate leading-tight flex items-center gap-1",
                if is_marmot {
                    LockIcon { class: "w-2.5 h-2.5 shrink-0".to_string() }
                }
                "{ev.title()}"
            }
            if pos.height >= 36.0 && !time_str.is_empty() {
                div { class: "text-[10px] opacity-90 truncate leading-tight", "{time_str}" }
            }
        }
    }
}

/// Skeleton loader for CalendarView
#[component]
pub fn CalendarViewSkeleton() -> Element {
    rsx! {
        div { class: "animate-pulse space-y-3",
            div { class: "h-10 bg-muted rounded-lg" }
            div { class: "grid grid-cols-7 gap-2",
                for _ in 0..7 {
                    div { class: "h-64 bg-muted rounded-lg" }
                }
            }
        }
    }
}
