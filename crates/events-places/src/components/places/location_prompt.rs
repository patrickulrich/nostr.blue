use crate::components::icons::{ArrowLeftIcon, CompassIcon, MapPinIcon, SearchIcon};
use crate::components::SheetTitle;
use crate::components::{Sheet, SheetContent, SheetSide};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::StaleGuard;
use crate::services::geocoding::{self, GeoLocation};
use dioxus::prelude::*;

const SEARCH_DEBOUNCE_MS: u32 = 200;
const MIN_SEARCH_CHARS: usize = 2;

fn apply_query_input(
    val: &str,
    guard: StaleGuard,
    mut query: Signal<String>,
    mut results: Signal<Vec<GeoLocation>>,
    mut is_searching: Signal<bool>,
    mut error: Signal<Option<String>>,
) -> Option<(u64, String)> {
    query.set(val.to_string());
    let token = guard.bump();
    let trimmed = val.trim();
    if trimmed.chars().count() >= MIN_SEARCH_CHARS {
        is_searching.set(true);
        error.set(None);
        Some((token, trimmed.to_string()))
    } else {
        results.set(vec![]);
        error.set(None);
        is_searching.set(false);
        None
    }
}

fn apply_search_outcome(
    token: u64,
    guard: StaleGuard,
    outcome: Result<Vec<GeoLocation>, String>,
    mut results: Signal<Vec<GeoLocation>>,
    mut is_searching: Signal<bool>,
    mut error: Signal<Option<String>>,
) -> bool {
    if guard.is_stale(token) {
        return false;
    }
    match outcome {
        Ok(locs) => {
            results.set(locs);
            error.set(None);
        }
        Err(err) => {
            results.set(vec![]);
            error.set(Some(err));
        }
    }
    is_searching.set(false);
    true
}

fn begin_gps_lookup(
    guard: StaleGuard,
    mut is_searching: Signal<bool>,
    mut error: Signal<Option<String>>,
) -> u64 {
    let token = guard.bump();
    is_searching.set(true);
    error.set(None);
    token
}

fn apply_gps_error(
    token: u64,
    guard: StaleGuard,
    err: String,
    mut is_searching: Signal<bool>,
    mut error: Signal<Option<String>>,
) -> bool {
    if guard.is_stale(token) {
        return false;
    }
    error.set(Some(err));
    is_searching.set(false);
    true
}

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
    let query = use_signal(String::new);
    let results = use_signal(Vec::<GeoLocation>::new);
    let mut is_searching = use_signal(|| false);
    let error = use_signal(|| None::<String>);
    let search_guard = use_stale_guard();

    rsx! {
        Sheet {
            open: open(),
            on_open_change: move |next: bool| {
                open.set(next);
                if !next {
                    search_guard.bump();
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
                                onclick: move |_| {
                                    search_guard.bump();
                                    props.on_close.call(());
                                },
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
                                        let val = e.value();
                                        if let Some((token, trimmed)) = apply_query_input(
                                            &val,
                                            search_guard,
                                            query,
                                            results,
                                            is_searching,
                                            error,
                                        ) {
                                            spawn(async move {
                                                crate::platform::timer::sleep_ms(SEARCH_DEBOUNCE_MS)
                                                    .await;
                                                if search_guard.is_stale(token) {
                                                    return;
                                                }
                                                let outcome =
                                                    geocoding::geocode_suggestions(&trimmed, 5)
                                                        .await;
                                                apply_search_outcome(
                                                    token,
                                                    search_guard,
                                                    outcome,
                                                    results,
                                                    is_searching,
                                                    error,
                                                );
                                            });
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
                                    let token = begin_gps_lookup(search_guard, is_searching, error);
                                    let on_select = on_select;
                                    spawn(async move {
                                        match crate::platform::geolocation::get_current_position().await {
                                            Ok((lat, lon)) => {
                                                if search_guard.is_stale(token) {
                                                    return;
                                                }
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
                                                if search_guard.is_stale(token) {
                                                    return;
                                                }
                                                is_searching.set(false);
                                                on_select.call(display);
                                            }
                                            Err(e) => {
                                                apply_gps_error(
                                                    token,
                                                    search_guard,
                                                    e,
                                                    is_searching,
                                                    error,
                                                );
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn sample_geo(name: &str) -> GeoLocation {
        GeoLocation {
            lat: 40.7128,
            lon: -74.0060,
            display_name: name.to_string(),
            city: Some(name.to_string()),
            state: None,
            country: Some("US".to_string()),
            country_code: Some("us".to_string()),
            place_type: Some("city".to_string()),
        }
    }

    #[test]
    fn rapid_typing_discards_stale_results_and_clearing_resets_loading() {
        static RAN: AtomicBool = AtomicBool::new(false);

        #[allow(non_snake_case)]
        fn Harness() -> Element {
            let guard = use_stale_guard();
            let query = use_signal(String::new);
            let results = use_signal(Vec::<GeoLocation>::new);
            let is_searching = use_signal(|| false);
            let error = use_signal(|| None::<String>);

            let (tok1, q1) =
                apply_query_input("New", guard, query, results, is_searching, error)
                    .expect("3-char query schedules search");
            assert_eq!(q1, "New");
            assert!(*is_searching.peek());
            assert!(error.peek().is_none());

            let (tok2, q2) =
                apply_query_input("New York", guard, query, results, is_searching, error)
                    .expect("8-char query schedules search");
            assert_eq!(q2, "New York");
            assert!(guard.is_stale(tok1));
            assert!(!guard.is_stale(tok2));

            // Stale response for "New" arriving out-of-order is ignored and keeps loading active.
            assert!(!apply_search_outcome(
                tok1,
                guard,
                Ok(vec![sample_geo("Newark")]),
                results,
                is_searching,
                error,
            ));
            assert!(results.peek().is_empty());
            assert!(*is_searching.peek());

            // Fresh response for "New York" commits and clears spinner.
            assert!(apply_search_outcome(
                tok2,
                guard,
                Ok(vec![sample_geo("New York")]),
                results,
                is_searching,
                error,
            ));
            assert_eq!(results.peek().len(), 1);
            assert_eq!(results.peek()[0].display_name, "New York");
            assert!(!*is_searching.peek());

            // Backspacing below 2 chars while a search is in flight clears results/error/loading
            // immediately and invalidates the pending token.
            let (tok3, _) =
                apply_query_input("Au", guard, query, results, is_searching, error)
                    .expect("2-char query schedules search");
            assert!(*is_searching.peek());
            assert!(
                apply_query_input("A", guard, query, results, is_searching, error).is_none()
            );
            assert!(!*is_searching.peek());
            assert!(results.peek().is_empty());
            assert!(error.peek().is_none());
            assert!(!apply_search_outcome(
                tok3,
                guard,
                Ok(vec![sample_geo("Austin")]),
                results,
                is_searching,
                error,
            ));
            assert!(results.peek().is_empty());
            assert!(!*is_searching.peek());

            // Whitespace-only input also resets cleanly without starting a search.
            assert!(
                apply_query_input("   ", guard, query, results, is_searching, error).is_none()
            );
            assert!(!*is_searching.peek());

            // Error on current token clears results, records error, and stops spinner.
            let (tok4, _) =
                apply_query_input("Berlin", guard, query, results, is_searching, error)
                    .expect("valid query schedules search");
            assert!(apply_search_outcome(
                tok4,
                guard,
                Err("rate limited".to_string()),
                results,
                is_searching,
                error,
            ));
            assert!(!*is_searching.peek());
            assert_eq!(error.peek().as_deref(), Some("rate limited"));

            // Typing supersedes an in-flight GPS lookup so its stale error cannot overwrite UI.
            let gps_tok = begin_gps_lookup(guard, is_searching, error);
            assert!(*is_searching.peek());
            assert!(error.peek().is_none());
            let (_tok5, _) =
                apply_query_input("Tokyo", guard, query, results, is_searching, error)
                    .expect("typing supersedes gps");
            assert!(guard.is_stale(gps_tok));
            assert!(!apply_gps_error(
                gps_tok,
                guard,
                "GPS denied".to_string(),
                is_searching,
                error,
            ));
            assert!(error.peek().is_none());
            assert!(*is_searching.peek());

            RAN.store(true, Ordering::SeqCst);
            rsx! {}
        }

        let mut vdom = VirtualDom::new(Harness);
        vdom.rebuild_in_place();
        assert!(RAN.load(Ordering::SeqCst));
    }
}
