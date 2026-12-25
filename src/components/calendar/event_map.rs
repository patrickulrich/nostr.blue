//! Shared event map component and marker layer built on `MapCanvas` / `MapHandle`.
//!
//! Powers `/events` (Map & Split views) and `/maps` (`EventsLayer`) with:
//! - Instant geohash pin placement + proxy-safe Photon fallback with progress pill
//! - Bidirectional hover highlight (`hovered_event_id` ↔ `MapJsEvent::FeatureHover`)
//! - Viewport pan/zoom "Search this area" using `visible_geohash_cells`
//! - "Near Me" GPS location trigger & "Open in full Maps ↗" deep link

use crate::{
    components::map::MapCanvas,
    platform::map::{MapHandle, MapJsEvent, MapPoint, MapViewport},
    routes::{MapQuery, Route},
    services::geocoding::{geocode, geohash_to_coords},
    stores::{calendar_store::UnifiedEvent, map_store::MapLayer},
    utils::validation::validate_css_dimension,
};
use dioxus::prelude::*;
use nostrblue_protocol::places::{visible_geohash_cells, Point};

pub fn event_query(personal: bool) -> MapQuery {
    let mut q = MapQuery::layers(vec![MapLayer::Events]);
    if personal {
        q.0.scope = Some("my".into());
    }
    q
}

#[component]
pub fn EventMarkers(
    handle: MapHandle,
    events: Vec<UnifiedEvent>,
    fit: bool,
    #[props(default = None)] hovered_id: Option<String>,
    #[props(default = None)] geocoding_status: Option<Signal<Option<(usize, usize)>>>,
) -> Element {
    let mut focused = use_signal(|| false);
    let mut cache = use_signal(std::collections::HashMap::<String, Option<Point>>::new);
    let guard = crate::hooks::use_stale_guard::use_stale_guard();

    use_effect(use_reactive(
        (&events, &hovered_id),
        move |(events, hovered)| {
            let stamp = guard.bump();
            spawn(async move {
                let mut pins = Vec::new();
                let mut missing = Vec::new();
                let pin = |event: &UnifiedEvent, point| {
                    let id: String = event.naddr().into();
                    let is_hovered = hovered.as_deref() == Some(id.as_str());
                    MapPoint {
                        id,
                        name: event.title().into(),
                        point,
                        highlight: is_hovered || !event.is_calendar_event(),
                    }
                };
                let mut draw = move |pins: &[MapPoint]| {
                    handle.set_points("events", pins, "#2563eb");
                    if fit && !*focused.peek() && !pins.is_empty() {
                        focused.set(true);
                        handle.fit_points(pins);
                    }
                };
                for e in &events {
                    if e.is_cancelled() {
                        continue;
                    }
                    if let Some(p) = e
                        .geohash()
                        .and_then(geohash_to_coords)
                        .and_then(|(a, b)| Point::new(a, b))
                    {
                        pins.push(pin(e, p));
                    } else if let Some(loc) = e
                        .location()
                        .filter(|v| !v.is_empty() && !crate::utils::nips::nip52::is_online_location(v))
                    {
                        missing.push((e, loc));
                    }
                }
                draw(&pins);

                // Never leak external geocoding calls when full SOCKS5/Tor proxy mode is active.
                if crate::platform::http::is_full_proxy_active() || missing.is_empty() {
                    if let Some(mut sig) = geocoding_status {
                        sig.set(None);
                    }
                    return;
                }

                // Pace fallback geocoding requests and reuse cached venue coordinates.
                let total_to_locate = missing.len().min(20);
                let mut located = 0usize;
                let mut requests = 0usize;
                for (e, loc) in missing {
                    if !cache.peek().contains_key(loc) {
                        if requests >= 20 {
                            continue;
                        }
                        if let Some(mut sig) = geocoding_status {
                            sig.set(Some((located, total_to_locate)));
                        }
                        if requests > 0 {
                            crate::platform::timer::sleep_ms(1100).await;
                        }
                        if guard.is_stale(stamp) {
                            return;
                        }
                        requests += 1;
                        let result = geocode(loc).await;
                        if guard.is_stale(stamp) {
                            return;
                        }
                        if let Ok(value) = result {
                            cache.write().insert(
                                loc.to_owned(),
                                value.and_then(|l| Point::new(l.lat, l.lon)),
                            );
                        }
                        located += 1;
                    }
                    if let Some(Some(p)) = cache.peek().get(loc) {
                        pins.push(pin(e, *p));
                        draw(&pins);
                    }
                }
                if let Some(mut sig) = geocoding_status {
                    sig.set(None);
                }
                if fit && !*focused.peek() && !pins.is_empty() {
                    focused.set(true);
                    handle.fit_points(&pins);
                }
            });
        },
    ));
    use_drop(move || handle.remove_layer("events"));
    rsx! {}
}

#[derive(Props, Clone, PartialEq)]
pub struct EventMapProps {
    pub events: Vec<UnifiedEvent>,
    #[props(default = "400px".to_string())]
    pub height: String,
    #[props(default = None)]
    pub hovered_event_id: Option<String>,
    #[props(default = None)]
    pub on_hover_event: Option<EventHandler<Option<String>>>,
    #[props(default = None)]
    pub on_search_area: Option<EventHandler<Vec<String>>>,
    #[props(default = None)]
    pub user_location: Option<Point>,
    #[props(default = false)]
    pub searching_area: bool,
}

#[component]
pub fn EventMap(props: EventMapProps) -> Element {
    let handle = use_hook(MapHandle::default);
    let mut ready = use_signal(|| false);
    let mut error = use_signal(String::new);
    let mut last_viewport = use_signal(|| None::<MapViewport>);
    let mut viewport_moved = use_signal(|| false);
    let mut locating_me = use_signal(|| false);
    let mut user_pt = use_signal(|| props.user_location);
    let geocoding_status = use_signal(|| None::<(usize, usize)>);
    let nav = navigator();
    let height = validate_css_dimension(&props.height).unwrap_or("400px");

    let prop_user_loc = props.user_location;
    use_effect(use_reactive((&prop_user_loc, &ready()), move |(pt, is_ready)| {
        if is_ready && let Some(p) = pt {
            user_pt.set(Some(p));
            handle.set_user_location(Some(p));
        }
    }));

    let on_hover = props.on_hover_event;
    let on_search_area = props.on_search_area;

    rsx! {
        div {
            class: "relative isolate rounded-xl border border-border overflow-hidden",
            style: "height: {height};",
            MapCanvas {
                handle,
                center: props.user_location.unwrap_or(Point { lat: 25., lon: 0. }),
                zoom: if props.user_location.is_some() { 10 } else { 2 },
                interactive: true,
                on_event: move |event| match event {
                    MapJsEvent::Ready { .. } => {
                        ready.set(true);
                        if let Some(p) = *user_pt.peek() {
                            handle.set_user_location(Some(p));
                        }
                    }
                    MapJsEvent::Viewport(v) => {
                        let had_prev = last_viewport.peek().is_some();
                        last_viewport.set(Some(v));
                        if had_prev {
                            viewport_moved.set(true);
                        }
                    }
                    MapJsEvent::FeatureSelect { id, .. } => {
                        if !id.is_empty() {
                            nav.push(Route::AddressViewer { address: id });
                        }
                    }
                    MapJsEvent::FeatureHover { id, .. } => {
                        if let Some(handler) = on_hover {
                            handler.call((!id.is_empty()).then_some(id));
                        }
                    }
                    MapJsEvent::Error { message } => error.set(message),
                    _ => {}
                },
            }
            if !ready() && error().is_empty() {
                EventMapSkeleton {}
            }
            if ready() {
                EventMarkers {
                    handle,
                    events: props.events.clone(),
                    fit: props.user_location.is_none(),
                    hovered_id: props.hovered_event_id.clone(),
                    geocoding_status: Some(geocoding_status),
                }
            }
            if !error().is_empty() {
                p { class: "absolute bottom-8 left-2 right-2 bg-background/95 border border-border rounded-lg p-2 text-xs text-destructive shadow",
                    "{error}"
                }
            }

            // Top-left: Open in full Maps
            Link {
                class: "absolute top-2.5 left-2.5 px-3 py-1.5 shadow rounded-lg bg-background/95 backdrop-blur border border-border text-primary text-xs font-medium hover:bg-accent transition",
                to: Route::Maps {
                    query: event_query(false),
                },
                "Open in full Maps ↗"
            }

            // Top-center: "Search this area" button when user pans/zooms
            if let Some(search_cb) = on_search_area {
                if *viewport_moved.read() || props.searching_area {
                    div { class: "absolute top-2.5 left-1/2 -translate-x-1/2 z-10",
                        button {
                            r#type: "button",
                            class: "px-3.5 py-1.5 rounded-full bg-primary text-primary-foreground text-xs font-semibold shadow-md hover:opacity-90 transition disabled:opacity-60",
                            disabled: props.searching_area,
                            onclick: move |_| {
                                if let Some(view) = *last_viewport.peek()
                                    && let Some(cov) = visible_geohash_cells(view.bounds, view.zoom as u8)
                                {
                                    viewport_moved.set(false);
                                    search_cb.call(cov.cells);
                                }
                            },
                            if props.searching_area {
                                "Searching area…"
                            } else {
                                "Search this area"
                            }
                        }
                    }
                }
            }

            // Top-right: Near Me GPS trigger
            button {
                r#type: "button",
                class: "absolute top-2.5 right-2.5 px-3 py-1.5 shadow rounded-lg bg-background/95 backdrop-blur border border-border text-foreground text-xs font-medium hover:bg-accent transition disabled:opacity-50",
                disabled: *locating_me.read(),
                onclick: move |_| {
                    locating_me.set(true);
                    spawn(async move {
                        if let Ok((lat, lon)) = crate::platform::geolocation::get_current_position().await
                            && let Some(pt) = Point::new(lat, lon)
                        {
                            user_pt.set(Some(pt));
                            handle.set_user_location(Some(pt));
                            handle.set_view(pt, 10);
                            if let Some(cb) = on_search_area
                                && let Some(cell) = pt.hash(4)
                            {
                                cb.call(vec![cell]);
                            }
                        }
                        locating_me.set(false);
                    });
                },
                if *locating_me.read() { "Locating…" } else { "📍 Near Me" }
            }

            // Bottom-left: Fallback geocoding progress pill
            if let Some((done, total)) = *geocoding_status.read() {
                if total > 0 {
                    div { class: "absolute bottom-2.5 left-2.5 px-2.5 py-1 rounded-full bg-background/90 backdrop-blur border border-border text-[11px] text-muted-foreground shadow",
                        "Locating venues ({done}/{total})…"
                    }
                }
            }
        }
    }
}

#[component]
pub fn EventMapSkeleton() -> Element {
    rsx! {
        div { class: "h-96 rounded-xl bg-muted animate-pulse flex items-center justify-center text-sm text-muted-foreground",
            "Loading map…"
        }
    }
}
