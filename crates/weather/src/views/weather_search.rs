use dioxus::prelude::*;
use nostrblue_ui::sheet::{Sheet, SheetContent, SheetSide, SheetTitle};
use nostrblue_ui::use_stale_guard;

use crate::stores::location_store;

#[component]
pub fn WeatherSearchView(on_navigate_home: EventHandler<()>) -> Element {
    rsx! {
        WeatherSearchInline { on_close: on_navigate_home }
    }
}

#[component]
pub fn WeatherSearchInline(on_close: EventHandler<()>) -> Element {
    let mut open = use_signal(|| true);
    let mut query = use_signal(String::new);
    let mut results = use_signal(Vec::<nostrblue_services_api::weather::LocationCandidate>::new);
    let mut is_searching = use_signal(|| false);
    let mut is_locating_gps = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let search_guard = use_stale_guard();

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
                class: "p-0 rounded-t-3xl max-h-[82vh] overflow-auto max-w-xl mx-auto".to_string(),
                div { class: "flex flex-col",
                    SheetTitle { class: "sr-only", "Search for a location" }
                    div { class: "sticky top-0 bg-background/95 backdrop-blur-md p-4 border-b border-border",
                        div { class: "flex items-center gap-2.5",
                            button {
                                r#type: "button",
                                aria_label: "Close search",
                                class: "p-2 hover:bg-accent rounded-xl text-muted-foreground hover:text-foreground transition cursor-pointer",
                                onclick: move |_| on_close.call(()),
                                nostrblue_icons::ArrowLeftIcon { class: "w-5 h-5".to_string() }
                            }
                            div { class: "relative flex-1",
                                input {
                                    class: "w-full bg-muted rounded-xl pl-3.5 pr-9 py-2.5 text-sm outline-hidden focus:ring-2 focus:ring-ring",
                                    r#type: "text",
                                    placeholder: "Search for a city...",
                                    value: "{query}",
                                    autofocus: true,
                                    oninput: move |e: Event<FormData>| {
                                        let val = e.value();
                                        query.set(val.clone());
                                        let trimmed = val.trim().to_string();
                                        let stamp = search_guard.bump();
                                        if trimmed.len() >= 2 {
                                            is_searching.set(true);
                                            error.set(None);
                                            spawn(async move {
                                                // Debounce typing to prevent request storms
                                                nostrblue_platform::timer::sleep_ms(280).await;
                                                if search_guard.is_stale(stamp) {
                                                    return;
                                                }
                                                match nostrblue_services_api::weather::nws_alerts::search_locations(&trimmed).await {
                                                    Ok(locs) => {
                                                        if !search_guard.is_stale(stamp) {
                                                            results.set(locs);
                                                            is_searching.set(false);
                                                        }
                                                    }
                                                    Err(e) => {
                                                        if !search_guard.is_stale(stamp) {
                                                            error.set(Some(e));
                                                            is_searching.set(false);
                                                        }
                                                    }
                                                }
                                            });
                                        } else {
                                            results.set(vec![]);
                                            is_searching.set(false);
                                            error.set(None);
                                        }
                                    },
                                }
                                if !query.read().is_empty() {
                                    button {
                                        r#type: "button",
                                        aria_label: "Clear search",
                                        class: "absolute right-2 top-1/2 -translate-y-1/2 p-1 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                        onclick: move |_| {
                                            search_guard.bump();
                                            query.set(String::new());
                                            results.set(vec![]);
                                            is_searching.set(false);
                                            error.set(None);
                                        },
                                        nostrblue_icons::XIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                            }
                        }
                    }

                    div { class: "p-4 space-y-2",
                        button {
                            r#type: "button",
                            disabled: *is_locating_gps.read(),
                            class: "w-full flex items-center gap-3 p-3.5 rounded-2xl bg-primary/10 hover:bg-primary/15 text-primary font-medium transition cursor-pointer disabled:opacity-60",
                            onclick: move |_| {
                                is_locating_gps.set(true);
                                error.set(None);
                                spawn(async move {
                                    match location_store::init_gps_location().await {
                                        Ok(_) => {
                                            is_locating_gps.set(false);
                                            on_close.call(());
                                        }
                                        Err(e) => {
                                            error.set(Some(e));
                                            is_locating_gps.set(false);
                                        }
                                    }
                                });
                            },
                            nostrblue_icons::MapPinIcon { class: "w-5 h-5 shrink-0".to_string() }
                            span { class: "text-sm",
                                if *is_locating_gps.read() {
                                    "Detecting current city..."
                                } else {
                                    "Use current location (GPS)"
                                }
                            }
                        }

                        if *is_searching.read() {
                            div { class: "flex justify-center py-8",
                                div { class: "w-6 h-6 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                            }
                        } else if let Some(err) = error.read().as_ref() {
                            p { class: "text-sm text-destructive text-center py-4", "{err}" }
                        } else {
                            for loc in results.read().iter() {
                                {
                                    let loc_clone = loc.clone();
                                    let sub = match (&loc.admin1, &loc.country) {
                                        (Some(a), Some(c)) => format!("{a}, {c}"),
                                        (None, Some(c)) => c.clone(),
                                        (Some(a), None) => a.clone(),
                                        _ => String::new(),
                                    };
                                    rsx! {
                                        button {
                                            key: "{loc.id}",
                                            r#type: "button",
                                            class: "w-full text-left p-3.5 rounded-2xl hover:bg-accent transition flex items-center justify-between gap-2 cursor-pointer",
                                            onclick: move |_| {
                                                location_store::add_location_from_candidate(&loc_clone);
                                                on_close.call(());
                                            },
                                            div { class: "min-w-0",
                                                div { class: "font-semibold text-sm text-foreground truncate", "{loc.name}" }
                                                if !sub.is_empty() {
                                                    div { class: "text-xs text-muted-foreground truncate", "{sub}" }
                                                }
                                            }
                                            nostrblue_icons::PlusIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                        }
                                    }
                                }
                            }
                            if !results.read().is_empty() {
                                p { class: "text-xs text-muted-foreground text-center pt-1",
                                    "{results.read().len()} locations found"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
