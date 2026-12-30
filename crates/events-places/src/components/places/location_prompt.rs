use crate::components::icons::{ArrowLeftIcon, CompassIcon, MapPinIcon, SearchIcon};
use crate::components::SheetTitle;
use crate::components::{Sheet, SheetContent, SheetSide};
use crate::services::geocoding::{self, GeoLocation};
use dioxus::prelude::*;

#[derive(Clone, PartialEq)]
pub struct LocationResult {
    pub lat: f64,
    pub lon: f64,
    pub display_name: String,
    pub city: Option<String>,
    pub state: Option<String>,
}

#[derive(Props, Clone, PartialEq)]
pub struct PlacesLocationSearchProps {
    pub on_select: EventHandler<LocationResult>,
    pub on_close: EventHandler<()>,
}

#[component]
pub fn PlacesLocationSearch(props: PlacesLocationSearchProps) -> Element {
    let mut open = use_signal(|| true);
    let mut query = use_signal(String::new);
    let mut results = use_signal(Vec::<GeoLocation>::new);
    let mut is_searching = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);

    rsx! {
        Sheet {
            open: open(),
            on_open_change: move |next: bool| {
                open.set(next);
                if !next {
                    props.on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Bottom,
                class: "p-0 rounded-t-2xl max-h-[80vh] overflow-y-auto scrollbar-styled".to_string(),
                div { class: "flex flex-col",
                    SheetTitle { class: "sr-only", "Search for a city" }
                    div { class: "sticky top-0 z-10 bg-background/90 backdrop-blur-md p-4 border-b border-border/70",
                        div { class: "flex items-center gap-2.5",
                            button {
                                r#type: "button",
                                class: "p-2 hover:bg-accent text-muted-foreground hover:text-foreground rounded-full transition cursor-pointer shrink-0",
                                title: "Close location search",
                                onclick: move |_| props.on_close.call(()),
                                ArrowLeftIcon { class: "w-4 h-4".to_string() }
                            }
                            div { class: "relative flex-1",
                                SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                                input {
                                    class: "w-full bg-muted/80 border border-border/70 rounded-xl pl-9 pr-4 py-2 text-sm text-foreground placeholder:text-muted-foreground outline-none focus:ring-2 focus:ring-blue-500/40 focus:border-blue-500/50 transition",
                                    r#type: "text",
                                    placeholder: "Search for a city or neighborhood…",
                                    value: "{query}",
                                    autofocus: true,
                                    oninput: move |e: Event<FormData>| {
                                        let val = e.value().clone();
                                        query.set(val.clone());
                                        if val.len() >= 2 {
                                            is_searching.set(true);
                                            error.set(None);
                                            spawn(async move {
                                                match geocoding::geocode_suggestions(&val, 5).await {
                                                    Ok(locs) => {
                                                        results.set(locs);
                                                        is_searching.set(false);
                                                    }
                                                    Err(err) => {
                                                        error.set(Some(err));
                                                        is_searching.set(false);
                                                    }
                                                }
                                            });
                                        } else {
                                            results.set(vec![]);
                                        }
                                    },
                                }
                            }
                        }
                    }

                    div { class: "p-4 space-y-2",
                        button {
                            r#type: "button",
                            class: "w-full flex items-center gap-3 p-3 rounded-xl bg-blue-500/10 hover:bg-blue-500/15 border border-blue-500/20 text-blue-600 dark:text-blue-400 font-medium transition cursor-pointer",
                            onclick: {
                                let on_select = props.on_select;
                                move |_| {
                                    is_searching.set(true);
                                    let on_select = on_select;
                                    spawn(async move {
                                        match crate::platform::geolocation::get_current_position().await {
                                            Ok((lat, lon)) => {
                                                let display = match geocoding::reverse_geocode_city(lat, lon).await {
                                                    Ok(Some(loc)) => LocationResult {
                                                        lat,
                                                        lon,
                                                        display_name: loc.display_name,
                                                        city: loc.city,
                                                        state: loc.state,
                                                    },
                                                    _ => LocationResult {
                                                        lat,
                                                        lon,
                                                        display_name: format!("{:.2}, {:.2}", lat, lon),
                                                        city: None,
                                                        state: None,
                                                    },
                                                };
                                                on_select.call(display);
                                            }
                                            Err(e) => {
                                                error.set(Some(e));
                                                is_searching.set(false);
                                            }
                                        }
                                    });
                                }
                            },
                            CompassIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { class: "text-sm", "Use current location" }
                        }

                        if *is_searching.read() {
                            div { class: "space-y-2 pt-2 animate-pulse",
                                for i in 0..3 {
                                    div {
                                        key: "loc-skel-{i}",
                                        class: "h-12 rounded-xl bg-muted/70",
                                    }
                                }
                            }
                        } else if let Some(err) = error.read().as_ref() {
                            p { class: "text-sm text-destructive text-center py-4", "{err}" }
                        } else {
                            for loc in results.read().iter() {
                                {
                                    let loc_clone = loc.clone();
                                    let on_select = props.on_select;
                                    rsx! {
                                        button {
                                            key: "{loc.display_name}",
                                            r#type: "button",
                                            class: "w-full flex items-start gap-2.5 text-left p-3 rounded-xl hover:bg-accent transition cursor-pointer",
                                            onclick: move |_| {
                                                on_select.call(LocationResult {
                                                    lat: loc_clone.lat,
                                                    lon: loc_clone.lon,
                                                    display_name: loc_clone.display_name.clone(),
                                                    city: loc_clone.city.clone(),
                                                    state: loc_clone.state.clone(),
                                                });
                                            },
                                            MapPinIcon { class: "w-4 h-4 text-muted-foreground shrink-0 mt-0.5".to_string() }
                                            div { class: "min-w-0",
                                                div { class: "font-medium text-sm text-foreground truncate", "{loc_clone.display_name}" }
                                                if let Some(city) = &loc_clone.city {
                                                    div { class: "text-xs text-muted-foreground",
                                                        {match (&loc_clone.state, &loc_clone.country) {
                                                            (Some(s), _) => format!("{}, {}", city, s),
                                                            _ => city.clone(),
                                                        }}
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            if !results.read().is_empty() {
                                p { class: "text-xs text-muted-foreground text-center pt-1 tabular-nums",
                                    "{results.read().len()} results"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
