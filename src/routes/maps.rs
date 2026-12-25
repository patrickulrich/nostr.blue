#[cfg(feature = "places")]
use crate::stores::map_cache as cache;
#[cfg(feature = "places")]
mod cameras;
mod events;
#[cfg(feature = "places")]
mod places;
#[cfg(feature = "scripture")]
mod scripture;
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
    website: Option<String>,
    venue_osm: Option<nostrblue_protocol::places::OsmId>,
}
impl Pin {
    fn new(point: Point, name: &str) -> Self {
        Self {
            point,
            name: name.into(),
            address: None,
            feature: None,
            website: None,
            venue_osm: None,
        }
    }
}
async fn resolve_naddr_pin(naddr: &str) -> Result<Pin, String> {
    let parsed = crate::utils::nips::nip19::parse_naddr(naddr)?;
    let event = crate::stores::nostr_client::fetch_event_by_coordinate_with_relays(
        parsed.kind,
        parsed.pubkey,
        parsed.identifier,
        parsed.relay_hints,
    )
    .await?
    .ok_or_else(|| "Location event not found".to_string())?;
    let name = crate::utils::event::tag_value(&event, "name")
        .or_else(|| crate::utils::event::tag_value(&event, "title"))
        .unwrap_or_else(|| "Nostr location".into());
    #[cfg(feature = "places")]
    if event.kind.as_u16() == 37515
        && let Some(place) = crate::services::places::parse_place(&event)
    {
        let mut pin = Pin::new(place.point(), &place.name);
        let addr = place.street_address();
        if !addr.is_empty() {
            pin.address = Some(addr);
        }
        pin.feature = Some(("places".into(), naddr.into()));
        return Ok(pin);
    }
    let layer = match event.kind.as_u16() {
        31922 | 31923 | 30313 => "events",
        30402 => "shop",
        _ => "places",
    };
    if let Some(p) = event
        .tags
        .iter()
        .filter(|t| t.as_slice().first().map(String::as_str) == Some("g"))
        .filter_map(|t| t.content())
        .max_by_key(|g| g.len())
        .and_then(Bounds::decode)
        .map(|b| b.center())
    {
        let mut pin = Pin::new(p, &name);
        pin.address = crate::utils::event::tag_value(&event, "location");
        pin.feature = Some((layer.into(), naddr.into()));
        return Ok(pin);
    }
    if let Some(loc) = crate::utils::event::tag_value(&event, "location")
        .filter(|l| !l.trim().is_empty() && !crate::utils::nips::nip52::is_online_location(l))
    {
        let mut pin = lookup(loc).await?;
        pin.name = name;
        pin.feature = Some((layer.into(), naddr.into()));
        return Ok(pin);
    }
    Err("No map coordinates on this event".into())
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
        website: None,
        venue_osm: None,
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
            } else if let Some(id) = &query.osm {
                pin.feature = Some(("osm".into(), id.to_string()));
            } else if let Some(addr) = &query.naddr {
                pin.feature = Some(("places".into(), addr.clone()));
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
    let mut show_offline = use_signal(|| false);
    let mut ready = use_signal(|| false);
    // App startup restores cached settings after the initial render. Only
    // explicit links own a temporary layer selection independent of that store.
    let saved = settings_store::SETTINGS.resolve().maps().read().clone();
    let layers = use_signal(|| {
        query.layer.clone().unwrap_or_else(|| {
            if query.list.is_some() {
                vec![]
            } else {
                saved.active_layers.clone()
            }
        })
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
                } else if let Some(naddr) = initial.naddr.clone() {
                    let stamp = guard.bump();
                    let label = initial.label.clone();
                    let dir = initial.dir;
                    notice.set("Loading location…".into());
                    spawn(async move {
                        let found = resolve_naddr_pin(&naddr).await;
                        if guard.is_stale(stamp) {
                            return;
                        }
                        match found {
                            Ok(mut pin) => {
                                if let Some(l) = label {
                                    pin.name = l;
                                }
                                handle.set_view(pin.point, 16);
                                choose(Some(pin));
                                directions.set(dir);
                            }
                            Err(e) => notice.set(e),
                        }
                    });
                } else if let Some(osm) = initial.osm.clone() {
                    #[cfg(feature = "places")]
                    {
                        let stamp = guard.bump();
                        let label = initial.label.clone();
                        let dir = initial.dir;
                        let is_deflock = initial
                            .layer
                            .as_ref()
                            .is_some_and(|ls| ls.contains(&MapLayer::Deflock));
                        notice.set("Loading OpenStreetMap place…".into());
                        spawn(async move {
                            let found = crate::services::places_directory::lookup(&osm).await;
                            if guard.is_stale(stamp) {
                                return;
                            }
                            if let Some(place) = found {
                                let mut pin = Pin::new(place.point(), &place.name);
                                if let Some(l) = label {
                                    pin.name = l;
                                }
                                let addr = place.street_address();
                                if !addr.is_empty() {
                                    pin.address = Some(addr);
                                }
                                pin.feature = if is_deflock
                                    && let Some(node) = osm.to_string().strip_prefix("osm:node:")
                                {
                                    Some(("deflock".into(), node.into()))
                                } else {
                                    Some(("osm".into(), osm.to_string()))
                                };
                                handle.set_view(pin.point, 16);
                                choose(Some(pin));
                                directions.set(dir);
                            } else {
                                notice.set("OpenStreetMap place unavailable".into());
                            }
                        });
                    }
                    #[cfg(not(feature = "places"))]
                    {
                        let _ = osm;
                    }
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
                pin.website = props["website"]
                    .as_str()
                    .filter(|s| crate::utils::validation::is_valid_http_url(s))
                    .map(String::from);
                pin.venue_osm = props["place_osm_id"]
                    .as_str()
                    .and_then(|s| s.replace('/', ":").parse().ok());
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
        div { class: "relative isolate w-full h-[calc(100dvh-4rem)] lg:h-[100dvh] min-h-96 bg-muted overflow-hidden",
            MapCanvas {
                handle,
                center,
                zoom,
                interactive: true,
                on_event,
            }
            div { class: "absolute inset-x-3 top-3 pt-safe-top lg:pt-0 sm:max-w-md flex flex-col gap-2 pointer-events-none",
                div { class: "{PANEL} flex items-center gap-1 p-1 pointer-events-auto",
                    div { class: "lg:hidden shrink-0",
                        crate::routes::MobileMenuAvatarTrigger {}
                    }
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
                        chapter: query.ch.is_some() && query.book.is_some() && query.tr.is_some(),
                        personal: query.scope.as_deref() == Some("my"),
                        deep,
                        notice,
                    }
                    button {
                        class: BUTTON,
                        onclick: move |_| show_offline.toggle(),
                        {
                            let pack_count = crate::stores::downloads::maps::MAP_PACKS.read().len();
                            if pack_count > 0 {
                                format!("Offline ({pack_count})")
                            } else {
                                "Offline".to_string()
                            }
                        }
                    }
                }
                if show_offline() {
                    OfflineMapsDrawer {
                        handle,
                        viewport,
                        on_close: move |_| show_offline.set(false),
                    }
                }
                {
                    #[cfg(feature = "scripture")]
                    rsx! {
                        if ready() && layers.read().contains(&MapLayer::Scripture)
                            && let (Some(tr), Some(book), Some(ch)) = (&query.tr, &query.book, query.ch)
                        {
                            scripture::ChapterLayer {
                                handle,
                                translation: tr.clone(),
                                book: book.clone(),
                                chapter: ch,
                                fit: focus.is_none(),
                                selection,
                                on_select: move |p: Pin| {
                                    handle.set_view(p.point, 10);
                                    choose(Some(p));
                                },
                            }
                        }
                    }
                    #[cfg(not(feature = "scripture"))]
                    {
                        rsx! {}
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
                        if ready() && let Some(naddr) = &query.list {
                            crate::routes::places::guides::GuideLayer { handle, naddr: naddr.clone() }
                        }
                        if let Some(p) = editing() {
                            crate::components::places::editor::PlaceEditorModal {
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
                div { class: "absolute bottom-7 inset-x-3 sm:right-auto sm:w-96 max-h-[48%] sm:max-h-[60%] overflow-y-auto scrollbar-styled {PANEL}",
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
                    r#type: "button",
                    class: "{BUTTON} inline-flex items-center justify-center cursor-pointer",
                    aria_label: "Close pin",
                    onclick: move |_| on_close.call(()),
                    crate::components::icons::XIcon { class: "w-4 h-4".to_string() }
                }
            }
            if let Some((layer, id)) = &pin.feature {
                if layer == "meetups" {
                    if let Some(ref site) = pin.website {
                        a {
                            class: "block text-primary",
                            href: site.clone(),
                            target: "_blank",
                            rel: "noopener noreferrer",
                            "Meetup details ↗"
                        }
                    }
                    {
                        #[cfg(feature = "places")]
                        rsx! {
                            if let Some(ref venue) = pin.venue_osm {
                                Link {
                                    class: "block text-primary",
                                    to: crate::routes::places::osm_route(venue),
                                    "Venue details"
                                }
                            }
                        }
                        #[cfg(not(feature = "places"))]
                        {
                            rsx! {}
                        }
                    }
                }
                if matches!(layer.as_str(), "places" | "events" | "shop") {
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
                        if layer == "osm" && let Ok(osm_id) = id.parse::<nostrblue_protocol::places::OsmId>() {
                            Link {
                                class: "block text-primary font-medium",
                                to: crate::routes::places::osm_route(&osm_id),
                                "Business details & reviews"
                            }
                        }
                        if layer == "guide" {
                            Link { class: "text-primary", to: crate::routes::places::guides::route(id), "View place" }
                        }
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
                    date: None,
                    time: None,
                    duplicate: None,
                },
                "Create event here"
            }
            if !directions {
                button { class: PRIMARY, onclick: move |_| on_directions.call(()), "Directions" }
            }
            ExternalNavMenu {
                point: pin.point,
                label: pin.name,
                address: pin.address,
                naddr: pin
                    .feature
                    .as_ref()
                    .filter(|(layer, _)| matches!(layer.as_str(), "places" | "events" | "shop"))
                    .map(|(_, id)| id.clone()),
            }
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
                    r#type: "button",
                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer ml-auto",
                    aria_label: "Close directions",
                    onclick: move |_| on_close.call(()),
                    crate::components::icons::XIcon { class: "w-4 h-4".to_string() }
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
    chapter: bool,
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
                    (MapLayer::Scripture, "Chapter places"),
                ]
                {
                    if l.available() && (l != MapLayer::Scripture || chapter) {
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
                    events::EventsLayer { handle, personal, viewport }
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

#[component]
fn OfflineMapsDrawer(
    handle: MapHandle,
    viewport: Signal<Option<MapViewport>>,
    on_close: EventHandler<()>,
) -> Element {
    use crate::platform::map::BasemapStyle;
    use crate::stores::downloads::maps as offline_maps;
    use nostrblue_services_api::pmtiles_extract::ExtractPlan;

    let saved_custom = match &settings_store::SETTINGS.resolve().maps().read().basemap {
        BasemapStyle::Custom(u) if u.contains(".pmtiles") => u.clone(),
        _ => String::new(),
    };
    let mut source_url = use_signal(move || saved_custom);
    let mut pack_name = use_signal(|| "Offline area".to_string());
    let mut max_zoom = use_signal(|| 12u8);
    let mut plan = use_signal(|| None::<ExtractPlan>);
    let mut planning = use_signal(|| false);
    let mut status = use_signal(String::new);

    let packs = offline_maps::MAP_PACKS.read().clone();
    let progress = offline_maps::MAP_DOWNLOAD_PROGRESS.read().clone();
    let active_basemap = settings_store::SETTINGS
        .resolve()
        .maps()
        .read()
        .basemap
        .clone();
    let busy = planning() || progress.is_some();

    rsx! {
        div { class: "{PANEL} p-3 space-y-3 text-sm pointer-events-auto max-h-[65dvh] overflow-y-auto scrollbar-styled",
            div { class: "flex items-center justify-between gap-2",
                h3 { class: "font-semibold", "Offline Maps" }
                button {
                    class: "text-xs text-muted-foreground hover:text-foreground",
                    onclick: move |_| on_close.call(()),
                    "Close"
                }
            }
            if let Some(prog) = progress {
                div { class: "space-y-1",
                    div { class: "text-xs font-medium", "{prog.label}" }
                    if let Some(tot) = prog.total_bytes.filter(|&t| t > 0) {
                        {
                            let pct = ((prog.fetched_bytes.min(tot) as f64 / tot as f64) * 100.0) as u32;
                            rsx! {
                                div { class: "h-1.5 bg-muted rounded-full overflow-hidden",
                                    div { class: "h-full bg-primary rounded-full transition-all", style: "width: {pct}%" }
                                }
                            }
                        }
                    }
                }
            }
            div { class: "space-y-2 border-b border-border pb-3",
                div { class: "text-xs font-medium text-muted-foreground", "Download current map view" }
                if let Some(view) = viewport() {
                    div { class: "text-xs text-muted-foreground font-mono",
                        "{view.bounds.south:.3},{view.bounds.west:.3} → {view.bounds.north:.3},{view.bounds.east:.3}"
                    }
                } else {
                    div { class: "text-xs text-muted-foreground", "Waiting for map viewport…" }
                }
                input {
                    class: "w-full rounded-lg bg-background border border-border px-2.5 py-1.5 text-xs",
                    placeholder: "Area name",
                    value: "{pack_name}",
                    oninput: move |e| pack_name.set(e.value()),
                }
                input {
                    class: "w-full rounded-lg bg-background border border-border px-2.5 py-1.5 text-xs",
                    placeholder: "Source .pmtiles URL (e.g. regional/planet PMTiles v3)",
                    value: "{source_url}",
                    oninput: move |e| {
                        source_url.set(e.value());
                        plan.set(None);
                    },
                }
                div { class: "flex items-center gap-2 flex-wrap",
                    select {
                        class: "rounded-lg bg-background border border-border px-2 py-1.5 text-xs",
                        aria_label: "Maximum zoom detail",
                        value: "{max_zoom}",
                        onchange: move |e| {
                            if let Ok(z) = e.value().parse::<u8>() {
                                max_zoom.set(z.clamp(6, 15));
                                plan.set(None);
                            }
                        },
                        option { value: "10", "Regional (z0–10)" }
                        option { value: "12", "City (z0–12)" }
                        option { value: "14", "Street (z0–14)" }
                    }
                    button {
                        class: BUTTON,
                        disabled: busy || viewport().is_none() || source_url().trim().is_empty(),
                        onclick: move |_| {
                            let Some(view) = viewport() else { return };
                            let url = source_url().trim().to_string();
                            let mz = max_zoom();
                            planning.set(true);
                            plan.set(None);
                            status.set("Calculating tile size…".into());
                            spawn(async move {
                                match offline_maps::plan_area_extract(url, view.bounds, 0, mz).await {
                                    Ok(p) => {
                                        let mb = p.estimated_bytes as f64 / (1024.0 * 1024.0);
                                        status.set(format!(
                                            "{} tiles ({} unique) · ~{mb:.1} MB",
                                            p.tiles.len(),
                                            p.unique_blob_count,
                                        ));
                                        plan.set(Some(p));
                                    }
                                    Err(e) => status.set(e),
                                }
                                planning.set(false);
                            });
                        },
                        if planning() { "Estimating…" } else { "Estimate size" }
                    }
                    if let Some(current_plan) = plan() {
                        button {
                            class: "rounded-xl bg-primary text-primary-foreground px-3 py-2 text-xs font-semibold disabled:opacity-50",
                            disabled: busy,
                            onclick: move |_| {
                                let p = current_plan.clone();
                                let name = pack_name().trim().to_string();
                                status.set(String::new());
                                spawn(async move {
                                    match offline_maps::download_area_extract(name, p).await {
                                        Ok(saved) => {
                                            plan.set(None);
                                            let _ = offline_maps::use_pack_as_basemap(saved.id.clone()).await;
                                            status.set(format!("Saved & activated \"{}\".", saved.name));
                                        }
                                        Err(e) => status.set(e),
                                    }
                                });
                            },
                            "Download area"
                        }
                    }
                }
                if !status().is_empty() {
                    p { role: "status", class: "text-xs text-muted-foreground", "{status}" }
                }
            }
            if !packs.is_empty() {
                div { class: "space-y-1.5",
                    div { class: "text-xs font-medium text-muted-foreground", "Saved packs" }
                    for pack in packs {
                        {
                            let is_active = matches!(&active_basemap, BasemapStyle::OfflinePack(id) if id == &pack.id);
                            let id_use = pack.id.clone();
                            let bounds = pack.bounds;
                            let mz = pack.max_zoom;
                            rsx! {
                                div { key: "{pack.id}", class: "flex items-center justify-between gap-2 text-xs",
                                    span { class: "truncate font-medium", "{pack.name}" }
                                    div { class: "flex items-center gap-1.5 shrink-0",
                                        if is_active {
                                            span { class: "px-2 py-0.5 rounded-full bg-primary/15 text-primary font-semibold", "Active" }
                                        } else {
                                            button {
                                                class: "px-2 py-1 rounded-lg bg-secondary hover:bg-accent",
                                                onclick: move |_| {
                                                    let id = id_use.clone();
                                                    if let Some(b) = bounds {
                                                        handle.set_view(b.center(), mz.clamp(4, 14));
                                                    }
                                                    spawn(async move {
                                                        let _ = offline_maps::use_pack_as_basemap(id).await;
                                                    });
                                                },
                                                "Use"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            div { class: "pt-1 flex justify-between items-center text-xs",
                Link {
                    to: Route::SettingsDownloads {},
                    class: "text-primary hover:underline",
                    "Import / Manage packs →"
                }
            }
        }
    }
}
