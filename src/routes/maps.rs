#[cfg(feature = "places")]
mod cache;
#[cfg(feature = "places")]
mod cameras;
mod events;
#[cfg(feature = "places")]
mod places;
use super::{MapQuery, Route};
use crate::{
    components::map::*,
    hooks::use_stale_guard::use_stale_guard,
    platform::map::*,
    stores::{
        map_store::{self, MapLayer},
        settings_store::{self, AppSettingsStoreExt},
    },
};
use dioxus::prelude::*;
use nostrblue_protocol::places::{Bounds, Point};
use nostrblue_services_api::{
    geocoding,
    routing::{self, RouteProfile, RouteRequest, RouteResult},
};

const PANEL: &str = "rounded-2xl bg-background text-foreground border border-border shadow-lg";
const BUTTON: &str = "rounded-xl bg-secondary px-3 py-2 text-sm hover:bg-accent font-medium";
const PRIMARY: &str =
    "rounded-xl bg-primary text-primary-foreground px-4 py-2 text-sm font-semibold";

#[derive(Clone, Debug, PartialEq)]
struct Pin {
    point: Point,
    name: String,
    address: Option<String>,
    feature: Option<(String, String)>,
}
impl Pin {
    fn new(point: Point, name: &str) -> Self {
        Self {
            point,
            name: name.into(),
            address: None,
            feature: None,
        }
    }
}
async fn lookup(s: String) -> Result<Pin, String> {
    let s = s.trim();
    if let Some((a, b)) = s.split_once(',')
        && let (Ok(lat), Ok(lon)) = (a.trim().parse(), b.trim().parse())
    {
        return Point::new(lat, lon)
            .map(|p| Pin::new(p, "Dropped pin"))
            .ok_or_else(|| "Coordinates out of range".into());
    }
    let loc = geocoding::geocode(s).await?.ok_or("No matching address")?;
    Ok(Pin {
        point: Point::new(loc.lat, loc.lon).ok_or("Invalid location")?,
        name: loc.display_name.clone(),
        address: Some(loc.display_name),
        feature: None,
    })
}
async fn gps() -> Result<Point, String> {
    let (a, b) = crate::platform::geolocation::get_current_position()
        .await
        .map_err(|_| "Location unavailable. Search or choose a point on the map.".to_string())?;
    Point::new(a, b).ok_or("Invalid location".into())
}

#[component]
pub fn Maps(query: MapQuery) -> Element {
    let key = query.to_string();
    rsx! {
        MapPage { key: "{key}", query }
    }
}
#[component]
fn MapPage(query: MapQuery) -> Element {
    let handle = use_hook(MapHandle::default);
    let bounds = query.g.as_deref().and_then(Bounds::decode);
    let focus = query.point.or_else(|| bounds.map(|b| b.center()));
    let previous = map_store::last_view();
    let center = focus
        .or_else(|| previous.map(|v| v.center))
        .unwrap_or(Point { lat: 25., lon: 0. });
    let zoom = query.z.unwrap_or_else(|| {
        if focus.is_some() {
            15
        } else {
            previous.map_or(2, |v| v.zoom as u8)
        }
    });
    let mut selection = use_signal(|| {
        focus.map(|p| {
            let mut pin = Pin::new(
                p,
                query
                    .label
                    .as_deref()
                    .or(query.g.as_deref())
                    .unwrap_or("Dropped pin"),
            );
            if query
                .layer
                .as_ref()
                .is_some_and(|ls| ls.contains(&MapLayer::Deflock))
                && let Some(id) = &query.osm
                && let Some(node) = id.to_string().strip_prefix("osm:node:")
            {
                pin.feature = Some(("deflock".into(), node.into()));
            }
            pin
        })
    });
    let mut directions = use_signal(|| query.dir);
    let mut picking = use_signal(|| false);
    let mut origin = use_signal(|| None::<Point>);
    let mut notice = use_signal(String::new);
    let mut viewport = use_signal(|| None::<MapViewport>);
    let mut adding =
        use_signal(|| cfg!(feature = "places") && query.mode.as_deref() == Some("add"));
    let mut editing = use_signal(|| None::<Point>);
    let mut ready = use_signal(|| false);
    // App startup restores cached settings after the initial render. Only
    // explicit links own a temporary layer selection independent of that store.
    let saved = settings_store::SETTINGS.resolve().maps().read().clone();
    let layers = use_signal(|| {
        query
            .layer
            .clone()
            .unwrap_or_else(|| saved.active_layers.clone())
    });
    let profile = query.profile.unwrap_or(saved.profile);
    let guard = use_stale_guard();
    let mut choose = move |pin: Option<Pin>| {
        guard.bump();
        notice.set(String::new());
        picking.set(false);
        origin.set(None);
        handle.clear_route();
        handle.set_geohash_box(None, "");
        handle.set_pin(pin.as_ref().map(|p| p.point));
        directions.set(false);
        selection.set(pin);
    };
    let mut search = move |s: String, dir: bool, label: Option<String>| {
        let stamp = guard.bump();
        notice.set("Searching…".into());
        spawn(async move {
            let found = lookup(s).await;
            if guard.is_stale(stamp) {
                return;
            }
            match found {
                Ok(mut pin) => {
                    if let Some(name) = label {
                        pin.name = name
                    }
                    handle.set_view(pin.point, 16);
                    choose(Some(pin));
                    directions.set(dir)
                }
                Err(e) => notice.set(e),
            }
        });
    };
    let nav = navigator();
    let initial = query.clone();
    let deep = query != MapQuery::default();
    let on_event = move |event| match event {
        MapJsEvent::Ready { .. } => {
            if !*ready.peek() {
                ready.set(true);
                if bounds.is_some() {
                    handle.set_geohash_box(bounds, initial.g.as_deref().unwrap_or_default())
                }
                if focus.is_some() {
                    handle.set_pin(focus)
                } else if let Some(q) = initial.q.clone() {
                    search(q, initial.dir, initial.label.clone())
                }
            }
        }
        MapJsEvent::Viewport(view) => {
            map_store::remember(view);
            viewport.set(Some(view));
        }
        MapJsEvent::Click(p) if adding() => {
            adding.set(false);
            editing.set(Some(p));
        }
        MapJsEvent::Click(p) if picking() => {
            origin.set(Some(p));
            picking.set(false);
            notice.set(String::new())
        }
        MapJsEvent::Click(p) => choose(Some(Pin::new(p, "Dropped pin"))),
        MapJsEvent::FeatureSelect { layer, id, props } => {
            if let Some(p) = props["lat"]
                .as_f64()
                .zip(props["lon"].as_f64())
                .and_then(|(a, b)| Point::new(a, b))
            {
                let mut pin = Pin::new(p, props["name"].as_str().unwrap_or("Place"));
                pin.feature = Some((layer, id));
                choose(Some(pin))
            }
        }
        MapJsEvent::Error { message } => notice.set(message),
        MapJsEvent::Navigate { route } => {
            if let Ok(r) = route.parse::<Route>() {
                nav.push(r);
            }
        }
        MapJsEvent::RequestDirections { lat, lon, name } => {
            if let Some(p) = Point::new(lat, lon) {
                choose(Some(Pin::new(p, &name)));
                directions.set(true)
            }
        }
        _ => {}
    };
    let can_locate = ready();
    rsx! {
        div { class: "relative isolate w-full h-[calc(100dvh-7rem)] md:h-[calc(100dvh-4rem)] min-h-96 bg-muted overflow-hidden",
            MapCanvas {
                handle,
                center,
                zoom,
                interactive: true,
                on_event,
            }
            div { class: "absolute inset-x-3 top-3 sm:max-w-md flex flex-col gap-2 pointer-events-none",
                div { class: "{PANEL} flex gap-1 p-1 pointer-events-auto",
                    MapSearchBar { on_search: move |s| search(s, false, None) }
                    button {
                        class: BUTTON,
                        disabled: !can_locate,
                        aria_label: "My location",
                        title: "My location",
                        onclick: move |_| {
                            let stamp = guard.bump();
                            notice.set("Locating…".into());
                            async move {
                                let result = gps().await;
                                if guard.is_stale(stamp) {
                                    return;
                                }
                                match result {
                                    Ok(p) => {
                                        handle.set_user_location(Some(p));
                                        handle.set_view(p, 16);
                                        notice.set(String::new())
                                    }
                                    Err(e) => notice.set(e),
                                }
                            }
                        },
                        "◎"
                    }
                }
                div { class: "flex gap-2 flex-wrap items-start pointer-events-auto",
                    BasemapSelector {}
                    MapLayerControls {
                        handle,
                        layers,
                        ready,
                        viewport,
                        adding,
                        personal: query.scope.as_deref() == Some("my"),
                        deep,
                        notice,
                    }
                }
                if adding() {
                    button {
                        class: "{PANEL} pointer-events-auto p-3",
                        onclick: move |_| adding.set(false),
                        "Tap the map to add a place · Cancel"
                    }
                }
                {
                    #[cfg(feature = "places")]
                    rsx! {
                        if let Some(p) = editing() {
                            crate::components::places::editor::PlaceCreateModal {
                                lat: p.lat,
                                lng: p.lon,
                                on_close: move |_| editing.set(None),
                                on_created: move |_| {
                                    editing.set(None);
                                    notice.set("Place queued for publishing".into())
                                },
                            }
                        }
                    }
                    #[cfg(not(feature = "places"))]
                    {
                        rsx! {}
                    }
                }
                {
                    #[cfg(feature = "weather")]
                    rsx! {
                        if ready() && layers.read().contains(&MapLayer::Radar) && let Some(view) = viewport() {
                            div { class: "{PANEL} pointer-events-auto",
                                nostrblue_weather::components::weather_radar::RadarControls { handle, point: view.center, server: saved.radar_url.clone() }
                                button {
                                    class: "text-xs text-primary px-3 pb-2",
                                    onclick: move |_| {
                                        use nostrblue_weather::stores::location_store::*;
                                        let Point { lat, lon } = view.center;
                                        add_location(SavedLocation {
                                            id: format!("map-{lat}-{lon}"),
                                            name: format!("{lat:.3}, {lon:.3}"),
                                            lat,
                                            lon,
                                            timezone: None,
                                            country: None,
                                            admin1: None,
                                            is_current_gps: false,
                                        });
                                        let idx = LOCATIONS
                                            .peek()
                                            .iter()
                                            .position(|l| (l.lat - lat).abs() < 0.01 && (l.lon - lon).abs() < 0.01);
                                        if let Some(idx) = idx {
                                            select_location(idx)
                                        }
                                        nav.push(Route::WeatherHome {});
                                    },
                                    "Forecast at map center ↗"
                                }
                            }
                        }
                    }
                    #[cfg(not(feature = "weather"))]
                    {
                        rsx! {}
                    }
                }
                if !notice().is_empty() {
                    button {
                        class: "{PANEL} pointer-events-auto px-3 py-2 text-sm text-left",
                        role: "status",
                        onclick: move |_| notice.set(String::new()),
                        "{notice}  ×"
                    }
                }
            }
            if let Some(pin) = selection() {
                div { class: "absolute bottom-7 inset-x-3 sm:right-auto sm:w-96 max-h-[48%] sm:max-h-[60%] overflow-auto {PANEL}",
                    MapInspectorSheet {
                        pin: pin.clone(),
                        on_close: move |_| choose(None),
                        directions: directions(),
                        on_directions: move |_| directions.set(true),
                    }
                    if directions() {
                        DirectionsPanel {
                            key: "{pin.point.lat}-{pin.point.lon}",
                            handle,
                            destination: pin.point,
                            profile,
                            origin,
                            picking,
                            on_close: move |_| {
                                directions.set(false);
                                picking.set(false);
                                origin.set(None);
                                handle.clear_route()
                            },
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn MapInspectorSheet(
    pin: Pin,
    directions: bool,
    on_close: EventHandler<()>,
    on_directions: EventHandler<()>,
) -> Element {
    let coords = format!("{:.6}, {:.6}", pin.point.lat, pin.point.lon);
    rsx! {
        div { class: "p-4 space-y-3",
            div { class: "flex justify-between items-start gap-2",
                div { class: "min-w-0",
                    h2 { class: "text-lg font-bold break-words", "{pin.name}" }
                    p { class: "text-sm text-muted-foreground tabular-nums", "{coords}" }
                }
                button {
                    class: BUTTON,
                    aria_label: "Close pin",
                    onclick: move |_| on_close.call(()),
                    "×"
                }
            }
            if let Some((layer, id)) = &pin.feature {
                if layer == "meetups" && id.starts_with("https://") {
                    a {
                        class: "block text-primary",
                        href: id.clone(),
                        target: "_blank",
                        rel: "noopener noreferrer",
                        "Meetup details ↗"
                    }
                }
                if matches!(layer.as_str(), "places" | "events") {
                    Link {
                        class: "block text-primary",
                        to: Route::AddressViewer {
                            address: id.clone(),
                        },
                        "View details"
                    }
                }
                {
                    #[cfg(feature = "places")]
                    rsx! {
                        if layer == "deflock" && let Ok(node) = id.parse::<u64>() {
                            cameras::CameraNotes { key: "{node}", node, point: pin.point }
                        }
                        if layer == "btcmap" && let Ok(mid) = id.parse::<u64>() {
                            places::MerchantInfo { key: "{mid}", id: mid, point: pin.point }
                        }
                    }
                    #[cfg(not(feature = "places"))]
                    {
                        rsx! {}
                    }
                }
            }
            Link {
                class: "block text-primary text-sm",
                to: Route::CalendarEventNew {
                    edit_naddr: None,
                    g: pin.point.hash(8),
                },
                "Create event here"
            }
            if !directions {
                button { class: PRIMARY, onclick: move |_| on_directions.call(()), "Directions" }
            }
            ExternalNavMenu { point: pin.point, label: pin.name, address: pin.address }
        }
    }
}

#[component]
fn DirectionsPanel(
    handle: MapHandle,
    destination: Point,
    profile: RouteProfile,
    mut origin: Signal<Option<Point>>,
    mut picking: Signal<bool>,
    on_close: EventHandler<()>,
) -> Element {
    let mut mode = use_signal(|| profile);
    let mut text = use_signal(String::new);
    let mut error = use_signal(String::new);
    let mut route = use_signal(|| None::<RouteResult>);
    let lookup_guard = use_stale_guard();
    let guard = use_stale_guard();
    let mut locate = move |s: Option<String>| {
        let stamp = lookup_guard.bump();
        error.set("Finding start…".into());
        spawn(async move {
            let start = match s {
                Some(s) => lookup(s).await.map(|pin| pin.point),
                None => gps().await.inspect(|p| handle.set_user_location(Some(*p))),
            };
            if lookup_guard.is_stale(stamp) {
                return;
            }
            match start {
                Ok(p) => {
                    origin.set(Some(p));
                    error.set(String::new())
                }
                Err(e) => error.set(e),
            }
        });
    };
    use_effect(move || {
        let stamp = guard.bump();
        handle.clear_route();
        route.set(None);
        let Some(start) = origin() else { return };
        let req = RouteRequest {
            origin: start,
            destination,
            profile: mode(),
        };
        let prefs = settings_store::SETTINGS.peek().maps.clone();
        error.set("Getting directions…".into());
        spawn(async move {
            let response = routing::route(req, prefs.routing, &prefs.routing_url).await;
            if guard.is_stale(stamp) {
                return;
            }
            match response {
                Ok(r) => {
                    handle.set_route_line(&r.coordinates, "#0284c7");
                    route.set(Some(r));
                    error.set(String::new())
                }
                Err(e) => error.set(e.message().into()),
            }
        });
    });
    rsx! {
        div { class: "border-t border-border p-4 space-y-3",
            div { class: "flex gap-2 items-center flex-wrap",
                for m in [RouteProfile::Driving, RouteProfile::Cycling, RouteProfile::Walking] {
                    button {
                        class: if m == mode() { PRIMARY } else { BUTTON },
                        onclick: move |_| mode.set(m),
                        "{m.name()}"
                    }
                }
                button {
                    aria_label: "Close directions",
                    onclick: move |_| on_close.call(()),
                    "×"
                }
            }
            form {
                class: "flex gap-1",
                onsubmit: move |e| {
                    e.prevent_default();
                    if !text().is_empty() {
                        locate(Some(text()))
                    }
                },
                input {
                    class: "grow min-w-0 rounded-xl px-3 py-2 border bg-background text-sm",
                    aria_label: "From",
                    placeholder: "From address or lat, lon",
                    value: text,
                    oninput: move |e| text.set(e.value()),
                }
                button { class: PRIMARY, r#type: "submit", "Go" }
            }
            div { class: "flex gap-2",
                button { class: BUTTON, onclick: move |_| locate(None), "My location" }
                button {
                    class: BUTTON,
                    onclick: move |_| {
                        lookup_guard.bump();
                        error.set(String::new());
                        picking.set(!picking())
                    },
                    if picking() {
                        "Tap map to start"
                    } else {
                        "Pick on map"
                    }
                }
            }
            if let Some(p) = origin() {
                p { class: "text-xs text-muted-foreground", "From {p.lat:.5}, {p.lon:.5}" }
            }
            if !error().is_empty() {
                p { class: "text-sm", role: "status", "{error}" }
            }
            if let Some(r) = route() {
                strong { {format!("{:.1} km · {} min", r.km, (r.seconds / 60.).ceil() as u32)} }
                ol { class: "text-sm list-decimal pl-5 space-y-2",
                    for step in r.steps {
                        li { "{step}" }
                    }
                }
            }
        }
    }
}

#[component]
fn MapLayerControls(
    handle: MapHandle,
    ready: Signal<bool>,
    viewport: Signal<Option<MapViewport>>,
    adding: Signal<bool>,
    personal: bool,
    mut layers: Signal<Vec<MapLayer>>,
    deep: bool,
    mut notice: Signal<String>,
) -> Element {
    use_effect(move || {
        if !deep {
            let next = settings_store::SETTINGS
                .resolve()
                .maps()
                .read()
                .active_layers
                .clone();
            if *layers.peek() != next {
                layers.set(next);
            }
        }
    });
    let mut toggle = move |l| {
        let mut next = layers();
        if next.contains(&l) {
            next.retain(|v| *v != l);
        } else {
            next.push(l)
        }
        layers.set(next.clone());
        if !deep {
            spawn(settings_store::update_maps(move |s| {
                s.replace_available(next)
            }));
        }
    };
    #[cfg(not(feature = "places"))]
    let _ = (viewport, adding);
    let enabled = move |l| ready() && layers.read().contains(&l);
    #[cfg(feature = "places")]
    let prefs = settings_store::SETTINGS.resolve().maps().read().clone();
    rsx! {
        details { class: "{PANEL} text-sm max-h-60 overflow-auto",
            summary { class: "cursor-pointer px-3 py-2 font-medium", "Layers" }
            div { class: "p-2 flex flex-col gap-2",
                for (l, name) in [
                    (MapLayer::Places, "Places"),
                    (MapLayer::BtcMap, "Bitcoin"),
                    (MapLayer::Deflock, "DeFlock"),
                    (MapLayer::Events, "Events"),
                    (MapLayer::Radar, "Radar"),
                ]
                {
                    if l.available() {
                        label { class: "flex items-center gap-2",
                            input {
                                r#type: "checkbox",
                                checked: layers().contains(&l),
                                onchange: move |_| toggle(l),
                            }
                            "{name}"
                        }
                    }
                }
                {
                    #[cfg(feature = "places")]
                    rsx! {
                        if enabled(MapLayer::Places) {
                            places::PlacesLayer { handle, viewport, adding }
                        }
                        if enabled(MapLayer::BtcMap) {
                            places::BitcoinLayer {
                                key: "{prefs.btcmap_url}",
                                handle,
                                base: prefs.btcmap_url.clone(),
                            }
                        }
                        if enabled(MapLayer::Deflock) {
                            cameras::CameraLayer {
                                key: "{prefs.deflock_url}",
                                handle,
                                viewport,
                                mirror: prefs.deflock_url.clone(),
                            }
                        }
                    }
                    #[cfg(not(feature = "places"))]
                    {
                        rsx! {}
                    }
                }
                if enabled(MapLayer::Events) {
                    events::EventsLayer { handle, personal }
                }
                if deep {
                    button {
                        class: BUTTON,
                        onclick: move |_| {
                            let active = layers();
                            spawn(async move {
                                settings_store::update_maps(move |s| s.replace_available(active)).await;
                                notice.set("Default layers saved".into())
                            });
                        },
                        "Save as default"
                    }
                    Link {
                        to: Route::Maps {
                            query: Default::default(),
                        },
                        "My default view"
                    }
                }
                Link { class: "text-primary", to: Route::Settings {}, "Settings" }
            }
        }
    }
}
