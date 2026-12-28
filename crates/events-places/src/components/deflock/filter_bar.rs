use crate::stores::deflock_store;
use dioxus::prelude::*;

#[component]
pub fn DeflockFilterBar() -> Element {
    let operators = deflock_store::get_unique_operators();
    let zones = vec!["traffic", "town", "parking", "other"];

    let current_filters = deflock_store::FILTERS.read().clone();
    let search = current_filters.search_query.clone();

    // Local echo of the search box. Writing `FILTERS` directly per keystroke
    // rebuilds the entire markerClusterGroup each time, which janks with a
    // warmed 50k-camera cache — so the global write is debounced. The local
    // signal keeps the input's displayed text in sync while the debounce is
    // pending (toggles still apply immediately).
    let mut search_input = use_signal(|| search);
    let mut search_debounce: Signal<Option<dioxus::core::Task>> = use_signal(|| None);

    // Cancel a pending debounce when the bar unmounts — the late FILTERS
    // write is harmless (global signal) but tidy is tidy.
    use_drop(move || {
        if let Some(task) = search_debounce.take() {
            task.cancel();
        }
    });

    rsx! {
        div { class: "bg-card text-card-foreground border border-border rounded-xl p-3 max-w-xs",
            input {
                class: "w-full bg-background border border-border rounded-lg px-3 py-2 text-sm text-foreground placeholder:text-muted-foreground mb-2",
                r#type: "text",
                placeholder: "Search cameras...",
                value: "{search_input}",
                oninput: move |e| {
                    let value = e.value();
                    search_input.set(value.clone());
                    if let Some(task) = search_debounce.take() {
                        task.cancel();
                    }
                    search_debounce.set(Some(spawn(async move {
                        crate::platform::timer::sleep(std::time::Duration::from_millis(250)).await;
                        let mut filters = deflock_store::FILTERS.read().clone();
                        filters.search_query = value;
                        *deflock_store::FILTERS.write() = filters;
                    })));
                }
            }

            div { class: "flex flex-wrap gap-1.5",
                for zone in zones {
                    {
                        let is_active = current_filters.zones.contains(zone);
                        let zone_label = match zone {
                            "traffic" => "Traffic",
                            "town" => "Town",
                            "parking" => "Parking",
                            _ => "Other",
                        };
                        rsx! {
                            button {
                                class: if is_active {
                                    "px-2.5 py-1 rounded-full text-xs font-medium bg-red-500 text-white"
                                } else {
                                    "px-2.5 py-1 rounded-full text-xs font-medium bg-secondary text-muted-foreground border border-border hover:bg-accent"
                                },
                                onclick: move |_| {
                                    let mut filters = deflock_store::FILTERS.read().clone();
                                    if filters.zones.contains(zone) {
                                        filters.zones.remove(zone);
                                    } else {
                                        filters.zones.insert(zone.to_string());
                                    }
                                    *deflock_store::FILTERS.write() = filters;
                                },
                                "{zone_label}"
                            }
                        }
                    }
                }
            }

            if !operators.is_empty() {
                details { class: "mt-2",
                    summary { class: "text-xs text-muted-foreground cursor-pointer hover:text-foreground",
                        "Operators ({operators.len()})"
                    }
                    div { class: "mt-1 max-h-32 overflow-y-auto scrollbar-styled",
                        for op in operators {
                            {
                                let is_active = current_filters.operators.contains(&op);
                                rsx! {
                                    label { class: "flex items-center gap-2 text-xs text-muted-foreground py-0.5",
                                        input {
                                            r#type: "checkbox",
                                            checked: is_active,
                                            onclick: move |_| {
                                                let mut filters = deflock_store::FILTERS.read().clone();
                                                if filters.operators.contains(&op) {
                                                    filters.operators.remove(&op);
                                                } else {
                                                    filters.operators.insert(op.clone());
                                                }
                                                *deflock_store::FILTERS.write() = filters;
                                            }
                                        }
                                        "{op}"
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
