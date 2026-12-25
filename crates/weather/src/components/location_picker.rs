use dioxus::prelude::*;
use nostrblue_services_api::weather::units::format_temperature_brief;
use nostrblue_ui::sheet::{Sheet, SheetContent, SheetSide, SheetTitle};

use crate::components::weather_illustrations::{hero_gradient_classes, WeatherConditionIcon};
use crate::stores::location_store::*;
use crate::stores::weather_settings::WEATHER_SETTINGS;
use crate::stores::weather_store;

#[component]
pub fn LocationPicker(on_close: EventHandler<()>, on_search: EventHandler<()>) -> Element {
    let mut open = use_signal(|| true);
    let locations = LOCATIONS.read().clone();
    let selected = *SELECTED_LOCATION_INDEX.read();
    let settings = WEATHER_SETTINGS.read();

    rsx! {
        Sheet {
            open: open(),
            on_open_change: move |next: bool| {
                open.set(next);
                if !next {
                    on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Bottom,
                class: "p-0 rounded-t-3xl max-h-[80vh] overflow-auto max-w-xl mx-auto".to_string(),
                div { class: "p-5 flex flex-col gap-3",
                    div { class: "flex items-center justify-between",
                        SheetTitle { class: "text-lg font-bold tracking-tight", "Saved Locations" }
                        button {
                            r#type: "button",
                            aria_label: "Close locations",
                            class: "p-2 hover:bg-accent rounded-xl text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| on_close.call(()),
                            nostrblue_icons::XIcon { class: "w-4 h-4".to_string() }
                        }
                    }

                    button {
                        r#type: "button",
                        class: "w-full flex items-center gap-3 p-3 rounded-2xl bg-primary/10 hover:bg-primary/15 text-primary font-medium transition cursor-pointer",
                        onclick: move |_| on_search.call(()),
                        div { class: "w-8 h-8 rounded-full bg-primary/15 flex items-center justify-center",
                            nostrblue_icons::PlusIcon { class: "w-4 h-4".to_string() }
                        }
                        span { class: "text-sm", "Add a city or use current GPS" }
                    }

                    div { class: "space-y-2",
                        for (i, loc) in locations.iter().enumerate() {
                            {
                                let is_selected = i == selected;
                                let cached = weather_store::get_weather_for_location(&loc.id);
                                let now_secs = nostrblue_platform::timestamp::now_secs();
                                let gradient = cached
                                    .as_ref()
                                    .map(|d| hero_gradient_classes(d.current.weather_code, d.current.is_day))
                                    .unwrap_or("from-slate-700 to-slate-800");
                                let temp = cached.as_ref().map(|d| {
                                    format_temperature_brief(d.current.temperature, settings.temperature_unit)
                                });
                                let cond = cached.as_ref().map(|d| {
                                    (d.current.weather_code, d.current.is_day, d.current.weather_code.description())
                                });
                                let hl = cached.as_ref().and_then(|d| {
                                    let day = d.daily.get(weather_store::today_index(d, now_secs))?;
                                    Some((
                                        format_temperature_brief(day.temperature_max, settings.temperature_unit),
                                        format_temperature_brief(day.temperature_min, settings.temperature_unit),
                                    ))
                                });
                                let loc_id = loc.id.clone();
                                let total = locations.len();
                                let ring = if is_selected {
                                    "ring-2 ring-primary ring-offset-2 ring-offset-background"
                                } else {
                                    ""
                                };

                                rsx! {
                                    div {
                                        key: "{loc.id}",
                                        class: "flex items-center gap-2",
                                        // Main clickable atmospheric city card (no nested buttons!)
                                        button {
                                            r#type: "button",
                                            class: "flex-1 min-w-0 flex items-center justify-between gap-3 px-4 py-3.5 rounded-2xl bg-gradient-to-r {gradient} text-white text-left transition hover:opacity-95 cursor-pointer {ring}",
                                            onclick: move |_| {
                                                select_location(i);
                                                on_close.call(());
                                            },
                                            div { class: "min-w-0",
                                                div { class: "flex items-center gap-1.5",
                                                    if loc.is_current_gps {
                                                        nostrblue_icons::MapPinIcon { class: "w-3.5 h-3.5 text-white/85 shrink-0".to_string() }
                                                    }
                                                    span { class: "font-semibold text-sm truncate", "{loc.name}" }
                                                }
                                                div { class: "text-xs text-white/80 mt-0.5 flex items-center gap-2",
                                                    if let Some((_, _, desc)) = cond {
                                                        span { "{desc}" }
                                                    } else if loc.is_current_gps {
                                                        span { "Current GPS location" }
                                                    } else {
                                                        span { "Tap to load forecast" }
                                                    }
                                                    if let Some((hi, lo)) = hl {
                                                        span { class: "opacity-60", "·" }
                                                        span { class: "tabular-nums", "H:{hi} L:{lo}" }
                                                    }
                                                }
                                            }
                                            div { class: "flex items-center gap-2 shrink-0",
                                                if let Some((code, is_day, _)) = cond {
                                                    WeatherConditionIcon {
                                                        code,
                                                        is_day,
                                                        class: "w-6 h-6".to_string(),
                                                    }
                                                }
                                                if let Some(t) = temp {
                                                    span { class: "nb-font-editorial text-2xl font-bold tabular-nums", "{t}" }
                                                }
                                            }
                                        }

                                        // Sibling reorder & delete controls (valid HTML, touch-friendly)
                                        if total > 1 {
                                            div { class: "flex flex-col gap-1 shrink-0",
                                                if !loc.is_current_gps && i > 0 && !locations[i - 1].is_current_gps {
                                                    button {
                                                        r#type: "button",
                                                        aria_label: "Move location up",
                                                        class: "p-1.5 rounded-lg bg-muted hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                                                        onclick: move |_| reorder_location(i, i - 1),
                                                        nostrblue_icons::ChevronUpIcon { class: "w-3.5 h-3.5".to_string() }
                                                    }
                                                }
                                                if !loc.is_current_gps && i + 1 < total {
                                                    button {
                                                        r#type: "button",
                                                        aria_label: "Move location down",
                                                        class: "p-1.5 rounded-lg bg-muted hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                                                        onclick: move |_| reorder_location(i, i + 1),
                                                        nostrblue_icons::ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                                                    }
                                                }
                                                button {
                                                    r#type: "button",
                                                    aria_label: "Remove location",
                                                    class: "p-1.5 rounded-lg bg-muted hover:bg-destructive/15 text-muted-foreground hover:text-destructive transition cursor-pointer",
                                                    onclick: move |_| remove_location(&loc_id),
                                                    nostrblue_icons::TrashOutlineIcon { class: "w-3.5 h-3.5".to_string() }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if locations.len() > 1 {
                        p { class: "text-xs text-muted-foreground text-center pt-1",
                            "Use the arrows or swipe on the hero card to switch between cities"
                        }
                    }
                }
            }
        }
    }
}
