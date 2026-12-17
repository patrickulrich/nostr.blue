use crate::{
    components::CopyButton,
    platform::{external_nav, map::*},
    routes::{MapQuery, Route},
    stores::{
        settings_store::{self, AppSettingsStoreExt},
        theme_store,
    },
};
use dioxus::prelude::*;
use nostrblue_protocol::places::Point;
use nostrblue_services_api::routing::{Provider, RouteProfile};

const FIELD: &str = "rounded-xl bg-background border border-border px-3 py-2 min-w-0 text-sm";
const ACTION: &str = "rounded-xl bg-secondary hover:bg-accent px-3 py-2 text-sm font-medium";
#[component]
pub fn MapCanvas(
    handle: MapHandle,
    center: Point,
    zoom: u8,
    interactive: bool,
    on_event: EventHandler<MapJsEvent>,
) -> Element {
    let style = settings_store::SETTINGS
        .resolve()
        .maps()
        .read()
        .basemap
        .clone();
    let dark = theme_store::is_dark_mode();
    let mut ready = use_signal(|| false);
    let next = style.clone();
    use_effect(use_reactive((&next, &dark), move |(next, dark)| {
        if ready()
            && let Err(message) = handle.set_basemap_style(&next, dark)
        {
            on_event.call(MapJsEvent::Error { message })
        }
    }));
    use_drop(move || handle.destroy());
    rsx! {
        div {
            id: handle.id(),
            class: "absolute inset-0 isolate",
            role: "region",
            aria_label: "Interactive map",
            onmounted: move |_| {
                let config = MapConfig {
                    center,
                    zoom,
                    interactive,
                    style: style.clone(),
                };
                let callback = EventHandler::new(move |event| {
                    if matches!(event, MapJsEvent::Ready { .. }) {
                        ready.set(true)
                    }
                    on_event.call(event)
                });
                async move {
                    if let Err(message) = handle.listen(config, dark, callback).await {
                        on_event.call(MapJsEvent::Error { message })
                    }
                }
            },
        }
    }
}

#[component]
#[allow(dead_code)]
pub fn MiniMap(point: Point, label: String) -> Element {
    let handle = use_hook(MapHandle::default);
    rsx! {
        div { class: "relative h-44 overflow-hidden rounded-2xl",
            MapCanvas {
                handle,
                center: point,
                zoom: 15,
                interactive: false,
                on_event: move |e| {
                    if matches!(e, MapJsEvent::Ready { .. }) {
                        handle.set_pin(Some(point))
                    }
                },
            }
            Link {
                class: "absolute top-2 left-2 bg-background rounded-xl px-3 py-2 shadow",
                to: Route::Maps {
                    query: MapQuery::pin(point, label),
                },
                "Open in Maps"
            }
        }
    }
}

#[component]
pub fn MapSearchBar(on_search: EventHandler<String>) -> Element {
    let mut text = use_signal(String::new);
    rsx! {
        form {
            class: "flex items-center gap-1 min-w-0 grow",
            onsubmit: move |e| {
                e.prevent_default();
                if !text().trim().is_empty() {
                    on_search.call(text())
                }
            },
            input {
                class: "bg-transparent min-w-0 grow px-3 py-2 text-sm",
                r#type: "search",
                aria_label: "Search maps",
                placeholder: "Address or lat, lon",
                value: text,
                oninput: move |e| text.set(e.value()),
            }
            button {
                r#type: "submit",
                class: "rounded-xl bg-primary text-primary-foreground px-4 py-2 font-semibold text-sm",
                "Search"
            }
        }
    }
}

#[component]
pub fn BasemapSelector() -> Element {
    let style = settings_store::SETTINGS
        .resolve()
        .maps()
        .read()
        .basemap
        .clone();
    let custom = matches!(style, BasemapStyle::Custom(_));
    let selected = if custom {
        "custom".to_string()
    } else {
        serde_json::to_value(style)
            .unwrap()
            .as_str()
            .unwrap()
            .to_string()
    };
    rsx! {
        select {
            class: FIELD,
            aria_label: "Basemap",
            value: selected,
            onchange: move |e| {
                if let Ok(style) = serde_json::from_value::<BasemapStyle>(e.value().into()) {
                    spawn(settings_store::update_maps(move |m| m.basemap = style));
                }
            },
            for (id, name) in [
                ("auto", "Auto"),
                ("dark", "Dark"),
                ("fiord", "Fiord"),
                ("positron", "Positron"),
                ("liberty", "Liberty"),
                ("bright", "Bright"),
                ("osm", "OSM Raster"),
            ]
            {
                option { value: id, "{name}" }
            }
            if custom {
                option { value: "custom", "Custom" }
            }
        }
    }
}

#[component]
pub fn MapPreferences() -> Element {
    let current = settings_store::SETTINGS.resolve().maps().read().clone();
    let mut draft = use_signal(|| current.clone());
    let mut custom = use_signal(|| match &current.basemap {
        BasemapStyle::Custom(url) => url.clone(),
        _ => String::new(),
    });
    use_effect(use_reactive((&current,), move |(saved,)| {
        custom.set(match &saved.basemap {
            BasemapStyle::Custom(url) => url.clone(),
            _ => String::new(),
        });
        draft.set(saved);
    }));
    let mut notice = use_signal(String::new);
    rsx! {
        details { class: "rounded-2xl border border-border p-4 space-y-3",
            summary { class: "font-semibold cursor-pointer", "Maps & directions" }
            div { class: "flex items-center justify-between",
                "Basemap"
                BasemapSelector {}
            }
            label { class: "grid gap-1 text-sm",
                "Custom style JSON, PMTiles or XYZ URL"
                input {
                    class: FIELD,
                    value: custom,
                    placeholder: "https://…",
                    oninput: move |e| custom.set(e.value()),
                }
            }
            div { class: "flex gap-2 flex-wrap",
                select {
                    class: FIELD,
                    aria_label: "Routing server",
                    value: format!("{:?}", draft().routing),
                    onchange: move |e| {
                        draft.write().routing = if e.value() == "Osrm" {
                            Provider::Osrm
                        } else {
                            Provider::Valhalla
                        };
                    },
                    option { value: "Valhalla", "Valhalla" }
                    option { value: "Osrm", "OSRM" }
                }
                select {
                    class: FIELD,
                    aria_label: "Default travel mode",
                    value: draft().profile.name(),
                    onchange: move |e| draft.write().profile = RouteProfile::parse(&e.value()).unwrap_or_default(),
                    for p in ["driving", "walking", "cycling"] {
                        option { value: p, "{p}" }
                    }
                }
            }
            label { class: "grid gap-1 text-sm",
                "Custom routing server"
                input {
                    class: FIELD,
                    placeholder: "Default provider",
                    value: draft().routing_url,
                    oninput: move |e| draft.write().routing_url = e.value(),
                }
            }
            if cfg!(feature = "places") {
                label { class: "grid gap-1 text-sm",
                    "BTCMap server"
                    input {
                        class: FIELD,
                        placeholder: "Default BTCMap v4 API",
                        value: draft().btcmap_url,
                        oninput: move |e| draft.write().btcmap_url = e.value(),
                    }
                }
                label { class: "grid gap-1 text-sm",
                    "Camera mirror"
                    input {
                        class: FIELD,
                        placeholder: "GeoJSON or PMTiles URL",
                        value: draft().deflock_url,
                        oninput: move |e| draft.write().deflock_url = e.value(),
                    }
                }
            }
            if cfg!(feature = "weather") {
                label { class: "grid gap-1 text-sm",
                    "Custom radar server"
                    input {
                        class: FIELD,
                        placeholder: "LibreWXR URL",
                        value: draft().radar_url,
                        oninput: move |e| draft.write().radar_url = e.value(),
                    }
                }
            }
            button {
                class: ACTION,
                onclick: move |_| {
                    let mut d = draft();
                    d.basemap = if custom().trim().is_empty() {
                        match &settings_store::SETTINGS.peek().maps.basemap {
                            BasemapStyle::Custom(_) => BasemapStyle::Auto,
                            s => s.clone(),
                        }
                    } else {
                        BasemapStyle::Custom(custom().trim().into())
                    };
                    for url in [
                        custom(),
                        d.routing_url.clone(),
                        d.btcmap_url.clone(),
                        d.deflock_url.clone(),
                        d.radar_url.clone(),
                    ] {
                        if !url.is_empty()
                            && let Err(err) = crate::platform::http::validate_outbound_url(
                                &url,
                                false,
                            )
                        {
                            notice.set(err);
                            return;
                        }
                    }
                    spawn(async move {
                        settings_store::update_maps(move |m| {
                                m.basemap = d.basemap;
                                m.routing_url = d.routing_url;
                                m.btcmap_url = d.btcmap_url;
                                m.radar_url = d.radar_url;
                                m.deflock_url = d.deflock_url;
                                m.routing = d.routing;
                                m.profile = d.profile;
                            })
                            .await;
                        notice.set("Saved".into());
                    });
                },
                "Save map settings"
            }
            span { class: "text-sm", "{notice}" }
        }
    }
}

#[component]
pub fn ExternalNavMenu(
    point: Point,
    label: String,
    #[props(default)] address: Option<String>,
    #[props(default)] naddr: Option<String>,
) -> Element {
    let coords = format!("{},{}", point.lat, point.lon);
    let google = format!("https://www.google.com/maps/dir/?api=1&destination={coords}");
    let apple = format!(
        "https://maps.apple.com/?daddr={coords}&q={}",
        urlencoding::encode(&label)
    );
    let osm = format!(
        "https://www.openstreetmap.org/?mlat={}&mlon={}#map=16/{}/{}",
        point.lat, point.lon, point.lat, point.lon
    );
    let link = format!(
        "https://nostr.blue{}",
        Route::Maps {
            query: MapQuery::pin(point, label.clone())
        }
    );
    let mut error = use_signal(String::new);
    let gps = label.clone();
    let destination = address.clone().unwrap_or_else(|| coords.clone());
    let url = google.clone();
    rsx! {
        div { class: "flex flex-wrap gap-2 text-sm",
            button {
                class: ACTION,
                onclick: move |_| {
                    let name = gps.clone();
                    async move {
                        if let Err(e) = external_nav::open_geo(point, &name).await {
                            error.set(e)
                        }
                    }
                },
                "Open in GPS"
            }
            button {
                class: ACTION,
                onclick: move |_| {
                    let data = (label.clone(), destination.clone(), url.clone());
                    async move {
                        if let Err(e) = external_nav::share(&data.0, &data.1, &data.2).await {
                            error.set(e)
                        }
                    }
                },
                "Share location"
            }
            if !error().is_empty() {
                p { role: "status", "{error}" }
            }
            details { class: "w-full",
                summary { class: "cursor-pointer py-1 text-primary", "Open externally or copy" }
                div { class: "flex flex-wrap gap-3 py-2 text-primary",
                    for (name, href) in [("Apple Maps", apple), ("Google Maps", google), ("OpenStreetMap", osm)] {
                        a {
                            href,
                            target: "_blank",
                            rel: "noopener noreferrer",
                            "{name} ↗"
                        }
                    }
                    CopyButton { value: coords, label: "Coordinates" }
                    CopyButton { value: link, label: "Map link" }
                    if let Some(h) = point.hash(8) {
                        CopyButton { value: format!("geo:{h}"), label: "Geohash" }
                    }
                    if let Some(addr) = address {
                        CopyButton { value: addr, label: "Address" }
                    }
                    if let Some(a) = naddr {
                        CopyButton { value: format!("nostr:{a}"), label: "Nostr link" }
                    }
                }
            }
        }
    }
}
