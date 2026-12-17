//! Both calendar surfaces share event positioning and navigation.
use crate::{
    components::map::MapCanvas,
    platform::map::{MapHandle, MapJsEvent, MapPoint},
    routes::{MapQuery, Route},
    services::geocoding::{geocode, geohash_to_coords},
    stores::{calendar_store::UnifiedEvent, map_store::MapLayer},
    utils::validation::validate_css_dimension,
};
use dioxus::prelude::*;
use nostrblue_protocol::places::Point;

pub fn event_query(personal: bool) -> MapQuery {
    let mut q = MapQuery::layers(vec![MapLayer::Events]);
    if personal {
        q.0.scope = Some("my".into());
    }
    q
}

#[component]
pub fn EventMarkers(handle: MapHandle, events: Vec<UnifiedEvent>, fit: bool) -> Element {
    let mut focused = use_signal(|| false);
    let mut cache = use_signal(std::collections::HashMap::<String, Option<Point>>::new);
    let guard = crate::hooks::use_stale_guard::use_stale_guard();
    use_effect(use_reactive((&events,), move |(events,)| {
        let stamp = guard.bump();
        spawn(async move {
            let mut pins = Vec::new();
            let mut missing = Vec::new();
            let pin = |event: &UnifiedEvent, point| MapPoint {
                id: event.naddr().into(),
                name: event.title().into(),
                point,
                highlight: !event.is_calendar_event(),
            };
            let mut draw = move |pins: &[MapPoint]| {
                handle.set_points("events", pins, "#2563eb");
                if fit && !*focused.peek() && !pins.is_empty() {
                    focused.set(true);
                    handle.fit_points(pins);
                }
            };
            for e in &events {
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
            // Pace requests and reuse results for shared venues across filter changes.
            let mut requests = 0;
            for (e, loc) in missing {
                if !cache.peek().contains_key(loc) {
                    if requests >= 20 {
                        continue;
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
                        cache
                            .write()
                            .insert(loc.to_owned(), value.and_then(|l| Point::new(l.lat, l.lon)));
                    }
                }
                if let Some(Some(p)) = cache.peek().get(loc) {
                    pins.push(pin(e, *p));
                    draw(&pins);
                }
            }
            if fit && !pins.is_empty() {
                handle.fit_points(&pins)
            }
        });
    }));
    use_drop(move || handle.remove_layer("events"));
    rsx! {}
}
#[derive(Props, Clone, PartialEq)]
pub struct EventMapProps {
    pub events: Vec<UnifiedEvent>,
    #[props(default = "400px".to_string())]
    pub height: String,
}
#[component]
pub fn EventMap(props: EventMapProps) -> Element {
    let handle = use_hook(MapHandle::default);
    let mut ready = use_signal(|| false);
    let mut error = use_signal(String::new);
    let nav = navigator();
    let height = validate_css_dimension(&props.height).unwrap_or("400px");
    rsx! {
        div {
            class: "relative isolate rounded-xl border border-border overflow-hidden",
            style: "height: {height};",
            MapCanvas {
                handle,
                center: Point { lat: 25., lon: 0. },
                zoom: 2,
                interactive: true,
                on_event: move |event| match event {
                    MapJsEvent::Ready { .. } => ready.set(true),
                    MapJsEvent::FeatureSelect { id, .. } => {
                        nav.push(Route::AddressViewer {
                            address: id,
                        });
                    }
                    MapJsEvent::Error { message } => error.set(message),
                    _ => {}
                },
            }
            if !ready() && error().is_empty() {
                EventMapSkeleton {}
            }
            if ready() {
                EventMarkers { handle, events: props.events, fit: true }
            }
            if !error().is_empty() {
                p { class: "absolute bottom-8 left-2 bg-background p-2", "{error}" }
            }
            Link {
                class: "absolute top-2 left-2 px-3 py-2 shadow rounded-lg bg-background text-primary text-sm",
                to: Route::Maps {
                    query: event_query(false),
                },
                "Open in full Maps ↗"
            }
        }
    }
}
#[component]
pub fn EventMapSkeleton() -> Element {
    rsx! {
        div { class: "h-96 rounded-xl bg-muted animate-pulse", "Loading map…" }
    }
}
