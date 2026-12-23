//! Kitchen Tools Drawer & Interactive Multi-Timer Dock
//!
//! Pure client-side cooking utilities: live multi-timer dock (can be seeded from direction
//! steps), oven temperature converter (°F ↔ °C), culinary volume/weight converter, and
//! smart ingredient substitutions lookup.
use crate::components::icons::{
    ClockIcon, PauseIcon, PlaySolidIcon, PlusIcon, RefreshIcon, SparklesIcon, TimerIcon,
    TrashBinIcon, XIcon,
};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use dioxus::prelude::*;
use nostrblue_protocol::recipes::allergens::COMMON_SWAPS;
use nostrblue_protocol::recipes::phases::format_timer_countdown;
use nostrblue_protocol::recipes::units::{celsius_to_fahrenheit, fahrenheit_to_celsius};

#[derive(Clone, Debug, PartialEq)]
pub struct ActiveKitchenTimer {
    pub id: String,
    pub label: String,
    pub total_secs: u64,
    pub remaining_secs: u64,
    pub running: bool,
}

/// Floating sticky multi-timer bar displayed when one or more recipe timers are active.
#[component]
pub fn KitchenTimerDock(timers: Signal<Vec<ActiveKitchenTimer>>) -> Element {
    // Tick all running timers every second
    let _ticker = use_future(move || async move {
        loop {
            crate::platform::timer::sleep_ms(1000).await;
            let any_running = timers.peek().iter().any(|t| t.running && t.remaining_secs > 0);
            if any_running {
                let mut list = timers.write();
                for t in list.iter_mut() {
                    if t.running && t.remaining_secs > 0 {
                        t.remaining_secs = t.remaining_secs.saturating_sub(1);
                        if t.remaining_secs == 0 {
                            t.running = false;
                        }
                    }
                }
            }
        }
    });

    let current = timers.read().clone();
    if current.is_empty() {
        return rsx! {};
    }

    rsx! {
        div { class: "sticky bottom-3 z-30 mx-auto max-w-2xl px-2",
            div { class: "rounded-2xl border border-primary/40 bg-background/95 backdrop-blur-md shadow-lg p-2.5 flex flex-wrap items-center gap-2",
                span { class: "inline-flex items-center gap-1 text-xs font-bold text-primary px-1.5",
                    TimerIcon { class: "w-4 h-4".to_string() }
                    "Timers"
                }
                for timer in current.iter() {
                    {
                        let tid_toggle = timer.id.clone();
                        let tid_reset = timer.id.clone();
                        let tid_del = timer.id.clone();
                        let done = timer.remaining_secs == 0;
                        let formatted = format_timer_countdown(timer.remaining_secs);
                        rsx! {
                            div {
                                key: "{timer.id}",
                                class: if done {
                                    "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-emerald-500/15 border border-emerald-500/40 text-xs font-semibold text-emerald-700 dark:text-emerald-300 animate-pulse"
                                } else {
                                    "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-muted border border-border text-xs font-medium text-foreground"
                                },
                                span { class: "max-w-24 truncate text-muted-foreground", "{timer.label}" }
                                span { class: "font-mono font-bold tabular-nums",
                                    if done { "DONE!" } else { "{formatted}" }
                                }
                                if !done {
                                    button {
                                        r#type: "button",
                                        class: "p-0.5 rounded-full hover:bg-accent cursor-pointer",
                                        title: if timer.running { "Pause" } else { "Resume" },
                                        onclick: move |_| {
                                            let mut list = timers.write();
                                            if let Some(t) = list.iter_mut().find(|x| x.id == tid_toggle) {
                                                t.running = !t.running;
                                            }
                                        },
                                        if timer.running {
                                            PauseIcon { class: "w-3 h-3".to_string() }
                                        } else {
                                            PlaySolidIcon { class: "w-3 h-3".to_string() }
                                        }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "p-0.5 rounded-full hover:bg-accent text-muted-foreground cursor-pointer",
                                    title: "Reset",
                                    onclick: move |_| {
                                        let mut list = timers.write();
                                        if let Some(t) = list.iter_mut().find(|x| x.id == tid_reset) {
                                            t.remaining_secs = t.total_secs;
                                            t.running = false;
                                        }
                                    },
                                    RefreshIcon { class: "w-3 h-3".to_string() }
                                }
                                button {
                                    r#type: "button",
                                    class: "p-0.5 rounded-full hover:bg-destructive/15 text-muted-foreground hover:text-destructive cursor-pointer",
                                    title: "Dismiss",
                                    onclick: move |_| {
                                        timers.write().retain(|x| x.id != tid_del);
                                    },
                                    XIcon { class: "w-3 h-3".to_string() }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Interactive Kitchen Tools modal: custom timer launcher, oven temp converter, volume/weight converter, swaps.
#[component]
pub fn KitchenToolsModal(
    on_close: EventHandler<()>,
    #[props(default)] on_add_timer: Option<EventHandler<(String, u64)>>,
) -> Element {
    let mut tab = use_signal(|| "Converters");
    let mut temp_f = use_signal(|| "350".to_string());
    let mut temp_c = use_signal(|| "177".to_string());
    let mut cups_in = use_signal(|| "1".to_string());
    let mut oz_in = use_signal(|| "4".to_string());
    let mut timer_label = use_signal(|| "Simmer".to_string());
    let mut timer_mins = use_signal(|| "10".to_string());
    let mut swap_filter = use_signal(String::new);

    let cups_val = cups_in.read().parse::<f64>().unwrap_or(0.0).max(0.0);
    let ml_from_cups = cups_val * 236.588;
    let tbsp_from_cups = cups_val * 16.0;
    let oz_val = oz_in.read().parse::<f64>().unwrap_or(0.0).max(0.0);
    let g_from_oz = oz_val * 28.3495;

    let query = swap_filter.read().trim().to_ascii_lowercase();
    let matching_swaps: Vec<_> = COMMON_SWAPS
        .iter()
        .filter(|s| {
            query.is_empty()
                || s.keyword.contains(&query)
                || s.substitute.to_ascii_lowercase().contains(&query)
        })
        .collect();

    rsx! {
        Modal {
            open: use_signal(|| true),
            size: ModalSize::Md,
            class: "bg-background p-5 mx-4 max-h-[88vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: Some(EventHandler::new(move |_| on_close.call(()))),
            div { class: "space-y-4",
                div { class: "flex items-center justify-between gap-2",
                    DialogTitle { class: "text-base font-bold flex items-center gap-2",
                        TimerIcon { class: "w-5 h-5 text-primary".to_string() }
                        "Kitchen Tools"
                    }
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground cursor-pointer",
                        onclick: move |_| on_close.call(()),
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }

                div { class: "flex gap-1.5 p-1 rounded-full bg-muted/70 text-xs",
                    for name in ["Converters", "Quick Timer", "Swaps"] {
                        button {
                            key: "kt-{name}",
                            r#type: "button",
                            class: if tab() == name {
                                "flex-1 py-1.5 rounded-full bg-background text-foreground font-semibold shadow-xs cursor-pointer"
                            } else {
                                "flex-1 py-1.5 rounded-full text-muted-foreground hover:text-foreground cursor-pointer"
                            },
                            onclick: move |_| tab.set(name),
                            "{name}"
                        }
                    }
                }

                if tab() == "Converters" {
                    div { class: "space-y-4",
                        // Oven temperature converter
                        div { class: "rounded-xl border border-border p-3.5 space-y-2.5",
                            p { class: "text-xs font-bold uppercase tracking-wide text-muted-foreground",
                                "Oven Temperature"
                            }
                            div { class: "grid grid-cols-2 gap-3",
                                div {
                                    label { class: "block text-xs text-muted-foreground mb-1", "Fahrenheit (°F)" }
                                    input {
                                        class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                                        r#type: "number",
                                        value: "{temp_f}",
                                        oninput: move |e| {
                                            let v = e.value();
                                            if let Ok(f) = v.parse::<f64>() {
                                                temp_c.set(format!("{:.0}", fahrenheit_to_celsius(f)));
                                            }
                                            temp_f.set(v);
                                        },
                                    }
                                }
                                div {
                                    label { class: "block text-xs text-muted-foreground mb-1", "Celsius (°C)" }
                                    input {
                                        class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                                        r#type: "number",
                                        value: "{temp_c}",
                                        oninput: move |e| {
                                            let v = e.value();
                                            if let Ok(c) = v.parse::<f64>() {
                                                temp_f.set(format!("{:.0}", celsius_to_fahrenheit(c)));
                                            }
                                            temp_c.set(v);
                                        },
                                    }
                                }
                            }
                        }

                        // Volume & weight quick converter
                        div { class: "rounded-xl border border-border p-3.5 space-y-3",
                            p { class: "text-xs font-bold uppercase tracking-wide text-muted-foreground",
                                "Volume & Weight"
                            }
                            div { class: "flex items-center gap-3",
                                input {
                                    class: "w-24 px-3 py-1.5 text-sm rounded-lg border border-border bg-background",
                                    r#type: "number",
                                    step: "0.25",
                                    value: "{cups_in}",
                                    oninput: move |e| cups_in.set(e.value()),
                                }
                                span { class: "text-xs text-muted-foreground",
                                    {format!("cups = {:.0} ml · {:.1} tbsp", ml_from_cups, tbsp_from_cups)}
                                }
                            }
                            div { class: "flex items-center gap-3",
                                input {
                                    class: "w-24 px-3 py-1.5 text-sm rounded-lg border border-border bg-background",
                                    r#type: "number",
                                    step: "0.5",
                                    value: "{oz_in}",
                                    oninput: move |e| oz_in.set(e.value()),
                                }
                                span { class: "text-xs text-muted-foreground",
                                    {format!("oz = {:.0} g · {:.2} lb", g_from_oz, oz_val / 16.0)}
                                }
                            }
                        }
                    }
                } else if tab() == "Quick Timer" {
                    div { class: "space-y-3",
                        div { class: "grid grid-cols-[1fr_6rem] gap-2",
                            div {
                                label { class: "block text-xs text-muted-foreground mb-1", "Label" }
                                input {
                                    class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                                    r#type: "text",
                                    value: "{timer_label}",
                                    oninput: move |e| timer_label.set(e.value()),
                                }
                            }
                            div {
                                label { class: "block text-xs text-muted-foreground mb-1", "Minutes" }
                                input {
                                    class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                                    r#type: "number",
                                    min: "1",
                                    value: "{timer_mins}",
                                    oninput: move |e| timer_mins.set(e.value()),
                                }
                            }
                        }
                        div { class: "flex flex-wrap gap-1.5",
                            for mins in [3u64, 5, 10, 15, 25, 45] {
                                button {
                                    key: "preset-{mins}",
                                    r#type: "button",
                                    class: "px-3 py-1 rounded-full text-xs font-medium bg-muted hover:bg-accent cursor-pointer",
                                    onclick: move |_| timer_mins.set(mins.to_string()),
                                    "{mins}m"
                                }
                            }
                        }
                        if let Some(add_cb) = on_add_timer {
                            button {
                                r#type: "button",
                                class: "w-full inline-flex items-center justify-center gap-1.5 px-4 py-2 rounded-full text-xs font-semibold bg-primary text-primary-foreground hover:bg-primary/90 cursor-pointer",
                                onclick: move |_| {
                                    let secs = timer_mins
                                        .read()
                                        .parse::<u64>()
                                        .unwrap_or(5)
                                        .max(1)
                                        * 60;
                                    let lbl = {
                                        let s = timer_label.read().trim().to_string();
                                        if s.is_empty() { format!("{}m", secs / 60) } else { s }
                                    };
                                    add_cb.call((lbl, secs));
                                    on_close.call(());
                                },
                                ClockIcon { class: "w-4 h-4".to_string() }
                                "Start Timer"
                            }
                        } else {
                            p { class: "text-xs text-muted-foreground",
                                "Open any recipe to dock multiple live timers alongside directions."
                            }
                        }
                    }
                } else {
                    div { class: "space-y-3",
                        input {
                            class: "w-full px-3 py-2 text-sm rounded-lg border border-border bg-background",
                            r#type: "search",
                            placeholder: "Filter swaps (butter, egg, cream, flour…)",
                            value: "{swap_filter}",
                            oninput: move |e| swap_filter.set(e.value()),
                        }
                        div { class: "space-y-2 max-h-64 overflow-y-auto scrollbar-styled",
                            for swap in matching_swaps {
                                div {
                                    key: "{swap.keyword}",
                                    class: "p-3 rounded-xl border border-border/70 bg-muted/30 space-y-0.5",
                                    div { class: "flex items-center gap-1.5 text-xs font-semibold text-foreground capitalize",
                                        SparklesIcon { class: "w-3.5 h-3.5 text-primary shrink-0".to_string() }
                                        "{swap.keyword}"
                                    }
                                    p { class: "text-xs text-foreground", "{swap.substitute}" }
                                    p { class: "text-[11px] text-muted-foreground", "{swap.note}" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[allow(dead_code)]
fn _keep_icons_used() {
    let _ = (PlusIcon, TrashBinIcon);
}
