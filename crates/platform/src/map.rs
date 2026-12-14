//! Shared typed Leaflet 1.9.4 bridge used by all map components (Weather Radar,
//! Calendar Events, Places, DeFlock).
//!
//! Centralizes:
//! - Idempotent CDN loading for Leaflet 1.9.4 and Leaflet.markercluster 1.5.3
//! - Unique container ID generation + automatic `use_drop` teardown of `window.leafletMaps`
//! - Safe JS serialization via `serde_json::to_string` for every dynamic parameter
//! - Shared dark-theme popup CSS, HTML escaping (`window.__placesEscapeHtml`),
//!   and OSRM directions helpers (`window.__requestDirectionsFor` / `__clearRouteFor`)
//! - Typed viewport and route polling helpers

use dioxus::prelude::*;
use dioxus_core::use_drop;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

static MAP_INSTANCE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// JavaScript that dynamically loads Leaflet CSS + JS from unpkg CDN.
/// Idempotent — safe to call multiple times. Uses a promise singleton.
const LEAFLET_LOAD_JS: &str = r#"
return await new Promise((resolve, reject) => {
    if (window.L) { dioxus.send("ok"); return; }
    if (window.leafletLoadingPromise) {
        window.leafletLoadingPromise.then(() => dioxus.send("ok")).catch(e => dioxus.send("error:" + e));
        return;
    }
    window.leafletLoadingPromise = new Promise((res, rej) => {
        let cssLoaded = false, jsLoaded = false, settled = false;
        const done = () => { if (!settled && cssLoaded && jsLoaded) { settled = true; res(); } };
        const fail = (msg) => { if (!settled) { settled = true; window.leafletLoadingPromise = null; rej(msg); } };
        const link = document.createElement('link');
        link.rel = 'stylesheet';
        link.href = 'https://unpkg.com/leaflet@1.9.4/dist/leaflet.css';
        link.integrity = 'sha384-sHL9NAb7lN7rfvG5lfHpm643Xkcjzp4jFvuavGOndn6pjVqS6ny56CAt3nsEVT4H';
        link.crossOrigin = 'anonymous';
        link.onload = () => { cssLoaded = true; done(); };
        link.onerror = () => fail('Leaflet CSS failed');
        document.head.appendChild(link);
        const script = document.createElement('script');
        script.src = 'https://unpkg.com/leaflet@1.9.4/dist/leaflet.js';
        script.integrity = 'sha384-cxOPjt7s7Iz04uaHJceBmS+qpjv2JkIHNVcuOrM+YHwZOmJGBXI00mdUXEq65HTH';
        script.crossOrigin = 'anonymous';
        script.onload = () => { jsLoaded = true; done(); };
        script.onerror = () => fail('Leaflet JS failed');
        document.head.appendChild(script);
    });
    window.leafletLoadingPromise.then(() => dioxus.send("ok")).catch(e => dioxus.send("error:" + e));
});
"#;

/// JavaScript that dynamically loads Leaflet.markercluster CSS + JS from unpkg CDN.
/// Requires Leaflet itself to be loaded first. Idempotent via `window.L.MarkerClusterGroup` check.
const MARKERCLUSTER_LOAD_JS: &str = r#"
return await new Promise((resolve, reject) => {
    if (!window.L) { dioxus.send("error:Leaflet not loaded"); return; }
    if (window.L.MarkerClusterGroup) { dioxus.send("ok"); return; }
    if (window.markerClusterLoadingPromise) {
        window.markerClusterLoadingPromise.then(() => dioxus.send("ok")).catch(e => dioxus.send("error:" + e));
        return;
    }
    window.markerClusterLoadingPromise = new Promise((res, rej) => {
        let css1 = false, css2 = false, jsLoaded = false, settled = false;
        const done = () => { if (!settled && css1 && css2 && jsLoaded) { settled = true; res(); } };
        const fail = (msg) => { if (!settled) { settled = true; window.markerClusterLoadingPromise = null; rej(msg); } };
        const link = document.createElement('link');
        link.rel = 'stylesheet';
        link.href = 'https://unpkg.com/leaflet.markercluster@1.5.3/dist/MarkerCluster.css';
        link.integrity = 'sha384-pmjIAcz2bAn0xukfxADbZIb3t8oRT9Sv0rvO+BR5Csr6Dhqq+nZs59P0pPKQJkEV';
        link.crossOrigin = 'anonymous';
        link.onload = () => { css1 = true; done(); };
        link.onerror = () => fail('MarkerCluster CSS failed');
        document.head.appendChild(link);
        const link2 = document.createElement('link');
        link2.rel = 'stylesheet';
        link2.href = 'https://unpkg.com/leaflet.markercluster@1.5.3/dist/MarkerCluster.Default.css';
        link2.integrity = 'sha384-wgw+aLYNQ7dlhK47ZPK7FRACiq7ROZwgFNg0m04avm4CaXS+Z9Y7nMu8yNjBKYC+';
        link2.crossOrigin = 'anonymous';
        link2.onload = () => { css2 = true; done(); };
        link2.onerror = () => fail('MarkerCluster Default CSS failed');
        document.head.appendChild(link2);
        const script = document.createElement('script');
        script.src = 'https://unpkg.com/leaflet.markercluster@1.5.3/dist/leaflet.markercluster.js';
        script.integrity = 'sha384-eXVCORTRlv4FUUgS/xmOyr66XBVraen8ATNLMESp92FKXLAMiKkerixTiBvXriZr';
        script.crossOrigin = 'anonymous';
        script.onload = () => { jsLoaded = true; done(); };
        script.onerror = () => fail('MarkerCluster JS failed');
        document.head.appendChild(script);
    });
    window.markerClusterLoadingPromise.then(() => dioxus.send("ok")).catch(e => dioxus.send("error:" + e));
});
"#;

/// Installs `window.__placesEscapeHtml` once per page.
/// Substituted as a named `format!()` argument — single braces only.
pub const ESCAPE_HTML_JS: &str = r#"
if (!window.__placesEscapeHtml) {
    window.__placesEscapeHtml = function(str) {
        if (!str) return '';
        return String(str).replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;').replace(/"/g,'&quot;').replace(/'/g,'&#39;');
    };
}
"#;

/// CSS that styles Leaflet popups with the nostr.blue dark theme.
/// Injects once per page via `window.__placesPopupStyleAdded`.
/// Substituted as a named `format!()` argument — single braces only.
pub const POPUP_STYLE_JS: &str = r#"
if (!window.__placesPopupStyleAdded) {
    const style = document.createElement('style');
    style.textContent = '.places-popup .leaflet-popup-content-wrapper{background:rgba(20,20,20,0.92);backdrop-filter:blur(10px);border-radius:12px;border:1px solid rgba(255,255,255,0.1);box-shadow:0 8px 32px rgba(0,0,0,0.5);color:#e5e5e5;padding:0;} .places-popup .leaflet-popup-content{margin:12px 16px;line-height:1.4;} .places-popup .leaflet-popup-tip{background:rgba(20,20,20,0.92);} .places-popup .leaflet-popup-close-button{color:#737373 !important;font-size:18px !important;top:6px !important;right:8px !important;} .places-popup .leaflet-popup-close-button:hover{color:#fff !important;}';
    document.head.appendChild(style);
    window.__placesPopupStyleAdded = true;
}
"#;

/// Global, stateless OSRM directions helpers shared by the Places and DeFlock
/// maps. Resolves the Leaflet map instance from `window.leafletMaps` at call
/// time and stores the route polyline on the map instance itself.
/// Substituted as a named `format!()` argument — single braces only.
pub const DIRECTIONS_HELPERS_JS: &str = r#"
if (!window.__requestDirectionsFor) {
    window.__requestDirectionsFor = async function(mapId, toLat, toLng, toName, color) {
        const map = (window.leafletMaps || new Map()).get(mapId);
        if (!map) { return; }
        const ul = window.__placesUserLocation;
        if (!ul) { alert('Location unavailable — enable location and try again'); return; }
        try {
            const url = 'https://router.project-osrm.org/route/v1/driving/'+ul.lng+','+ul.lat+';'+toLng+','+toLat+'?overview=full&geometries=geojson';
            const resp = await fetch(url);
            const data = await resp.json();
            if (!data.routes || !data.routes.length) { alert('No route found'); return; }
            const route = data.routes[0];
            const coords = route.geometry.coordinates.map(c => [c[1], c[0]]);
            if (map.__placesRouteLayer) { map.removeLayer(map.__placesRouteLayer); }
            map.__placesRouteLayer = L.polyline(coords, {
                color: color || '#7c3aed', weight: 5, opacity: 0.8, dashArray: '10, 8'
            }).addTo(map);
            map.fitBounds(map.__placesRouteLayer.getBounds(), { padding: [60, 60] });
            window.__placesRouteInfo = {
                distance_km: (route.distance / 1000).toFixed(1),
                duration_min: (route.duration / 60).toFixed(0),
                dest_name: toName,
                dest_lat: toLat,
                dest_lng: toLng
            };
        } catch(e) {
            console.error('OSRM error:', e);
            alert('Route fetch failed');
        }
    };
}
if (!window.__clearRouteFor) {
    window.__clearRouteFor = function(mapId) {
        const map = (window.leafletMaps || new Map()).get(mapId);
        if (map && map.__placesRouteLayer) {
            map.removeLayer(map.__placesRouteLayer);
            map.__placesRouteLayer = null;
        }
        window.__placesRouteInfo = null;
    };
}
"#;

/// Base tile layer preset for `init_map`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TilePreset {
    OpenStreetMap,
    OpenStreetMapNoAttribution,
    CartoDark,
}

/// Configuration for initializing a Leaflet map instance inside a container.
#[derive(Clone, Debug)]
pub struct MapInitConfig {
    pub lat: f64,
    pub lng: f64,
    pub zoom: u8,
    pub min_zoom: Option<u8>,
    pub max_zoom: Option<u8>,
    pub zoom_control: bool,
    pub attribution_control: bool,
    pub tile_preset: TilePreset,
    pub dark_popups: bool,
    pub enable_directions: bool,
    /// When set, `moveend` updates `window[key]` with `{lat, lng, radius_km, zoom}`.
    pub viewport_key: Option<&'static str>,
    /// Also seed `window[viewport_key]` with the initial viewport right after init.
    pub seed_initial_viewport: bool,
    /// Optional JS snippet executed inside the init IIFE with `map` and `mapId` in scope.
    pub extra_init_js: Option<String>,
}

/// Viewport snapshot written by Leaflet `moveend` listeners.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
pub struct ViewportSnapshot {
    pub lat: f64,
    pub lng: f64,
    pub radius_km: f64,
    pub zoom: f64,
}

/// Driving route summary produced by `window.__requestDirectionsFor`.
#[derive(Clone, Debug, PartialEq)]
pub struct RouteInfoSnapshot {
    pub distance_km: f64,
    pub duration_min: f64,
    pub dest_name: String,
    pub dest_lat: f64,
    pub dest_lng: f64,
}

/// Simple Leaflet marker payload for `set_simple_markers`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimpleMarker {
    pub lat: f64,
    pub lng: f64,
    pub popup: String,
    pub event_id: String,
}

/// Handle owning a unique Leaflet container ID and automatic `use_drop` teardown.
#[derive(Clone, Copy)]
pub struct LeafletMapHandle {
    pub container_id: Signal<String>,
    pub unmounted: Signal<bool>,
}

impl LeafletMapHandle {
    pub fn id(&self) -> String {
        self.container_id.read().clone()
    }

    pub fn is_unmounted(&self) -> bool {
        *self.unmounted.read()
    }
}

/// Allocate a unique container ID for a Leaflet map and register automatic
/// teardown on component unmount.
///
/// `extra_cleanup_js`, if provided, runs inside the teardown IIFE with `mapId`
/// in scope (e.g. cleaning up component-specific layer maps).
pub fn use_leaflet_map(
    prefix: &'static str,
    extra_cleanup_js: Option<&'static str>,
) -> LeafletMapHandle {
    let container_id = use_signal(|| {
        format!(
            "{prefix}-{}-{}",
            crate::timestamp::now_millis(),
            MAP_INSTANCE_COUNTER.fetch_add(1, Ordering::Relaxed),
        )
    });
    let mut unmounted = use_signal(|| false);

    use_drop(move || {
        unmounted.set(true);
        let id = container_id.read().clone();
        destroy_map(&id, extra_cleanup_js);
    });

    LeafletMapHandle {
        container_id,
        unmounted,
    }
}

/// Load Leaflet 1.9.4 (and optionally Leaflet.markercluster 1.5.3) idempotently.
pub async fn ensure_leaflet_loaded(with_marker_cluster: bool) -> Result<(), String> {
    let mut eval = dioxus::document::eval(LEAFLET_LOAD_JS);
    let result: String = eval.recv().await.unwrap_or_default();
    if let Some(err) = result.strip_prefix("error:") {
        return Err(err.to_string());
    }
    if with_marker_cluster {
        let mut mc_eval = dioxus::document::eval(MARKERCLUSTER_LOAD_JS);
        let mc_result: String = mc_eval.recv().await.unwrap_or_default();
        if let Some(err) = mc_result.strip_prefix("error:") {
            return Err(err.to_string());
        }
    }
    Ok(())
}

/// Build the JavaScript string for `init_map` (factored out for unit testing).
pub fn build_init_map_js(id: &str, cfg: &MapInitConfig) -> String {
    let id_json = serde_json::to_string(id).unwrap_or_else(|_| "\"\"".to_string());
    let lat_json = serde_json::to_string(&cfg.lat).unwrap_or_else(|_| "0".to_string());
    let lng_json = serde_json::to_string(&cfg.lng).unwrap_or_else(|_| "0".to_string());
    let zoom = cfg.zoom;
    let min_zoom_opt = cfg
        .min_zoom
        .map(|z| format!("minZoom: {z},"))
        .unwrap_or_default();
    let max_zoom_opt = cfg
        .max_zoom
        .map(|z| format!("maxZoom: {z},"))
        .unwrap_or_default();
    let zoom_control = if cfg.zoom_control { "true" } else { "false" };
    let attribution_control = if cfg.attribution_control {
        "true"
    } else {
        "false"
    };

    let tile_js = match cfg.tile_preset {
        TilePreset::OpenStreetMap => {
            r#"L.tileLayer('https://{s}.tile.openstreetmap.org/{z}/{x}/{y}.png', {
                attribution: '&copy; <a href="https://www.openstreetmap.org/copyright">OpenStreetMap</a> contributors',
                maxZoom: 19
            }).addTo(map);"#
        }
        TilePreset::OpenStreetMapNoAttribution => {
            r#"L.tileLayer('https://{s}.tile.openstreetmap.org/{z}/{x}/{y}.png', {
                maxZoom: 19
            }).addTo(map);"#
        }
        TilePreset::CartoDark => {
            r#"L.tileLayer('https://{s}.basemaps.cartocdn.com/dark_all/{z}/{x}/{y}{r}.png', {
                attribution: '&copy; <a href="https://www.openstreetmap.org/copyright">OpenStreetMap</a> &copy; <a href="https://carto.com/">CARTO</a>',
                subdomains: 'abcd',
                maxZoom: 19
            }).addTo(map);
            L.control.attribution({ position: 'bottomright', prefix: false }).addTo(map);"#
        }
    };

    let popup_style = if cfg.dark_popups { POPUP_STYLE_JS } else { "" };
    let directions_helpers = if cfg.enable_directions {
        DIRECTIONS_HELPERS_JS
    } else {
        ""
    };

    let viewport_js = if let Some(key) = cfg.viewport_key {
        let key_json = serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string());
        let seed_js = if cfg.seed_initial_viewport {
            format!(
                r#"
                const __initC = map.getCenter();
                const __initNe = map.getBounds().getNorthEast();
                const __initR = L.latLng(__initC.lat, __initC.lng).distanceTo(L.latLng(__initNe.lat, __initNe.lng));
                window[{key_json}] = {{ lat: __initC.lat, lng: __initC.lng, radius_km: __initR / 1000, zoom: map.getZoom() }};
                "#
            )
        } else {
            String::new()
        };
        format!(
            r#"
            window[{key_json}] = null;
            map.on('moveend', () => {{
                const c = map.getCenter();
                const ne = map.getBounds().getNorthEast();
                const radiusM = L.latLng(c.lat, c.lng).distanceTo(L.latLng(ne.lat, ne.lng));
                window[{key_json}] = {{
                    lat: c.lat,
                    lng: c.lng,
                    radius_km: radiusM / 1000,
                    zoom: map.getZoom()
                }};
            }});
            {seed_js}
            "#
        )
    } else {
        String::new()
    };

    let extra_js = cfg.extra_init_js.as_deref().unwrap_or("");

    format!(
        r#"
        if (!window.L) {{ return "false"; }}
        {escape_html}
        {popup_style}
        const mapId = {id_json};
        const maps = window.leafletMaps || new Map();
        if (maps.has(mapId)) {{ maps.get(mapId).remove(); }}
        const container = document.getElementById(mapId);
        if (!container) {{ return "false"; }}
        const map = L.map(mapId, {{
            center: [{lat_json}, {lng_json}],
            zoom: {zoom},
            {min_zoom_opt}
            {max_zoom_opt}
            zoomControl: {zoom_control},
            attributionControl: {attribution_control}
        }});
        {tile_js}
        window.leafletMaps = maps;
        maps.set(mapId, map);
        {directions_helpers}
        {viewport_js}
        {extra_js}
        return "true";
        "#,
        escape_html = ESCAPE_HTML_JS,
        popup_style = popup_style,
        id_json = id_json,
        lat_json = lat_json,
        lng_json = lng_json,
        zoom = zoom,
        min_zoom_opt = min_zoom_opt,
        max_zoom_opt = max_zoom_opt,
        zoom_control = zoom_control,
        attribution_control = attribution_control,
        tile_js = tile_js,
        directions_helpers = directions_helpers,
        viewport_js = viewport_js,
        extra_js = extra_js,
    )
}

/// Initialize a Leaflet map in the DOM element with `id`.
pub async fn init_map(id: &str, cfg: &MapInitConfig) -> Result<(), String> {
    let script = build_init_map_js(id, cfg);
    let result: String = dioxus::document::eval(&script)
        .join()
        .await
        .unwrap_or_default();
    if result == "true" {
        Ok(())
    } else {
        Err(format!("Failed to initialize Leaflet map '{id}'"))
    }
}

/// Synchronously fire-and-forget teardown of a Leaflet map (safe inside `use_drop`).
pub fn destroy_map(id: &str, extra_cleanup_js: Option<&str>) {
    let id_json = serde_json::to_string(id).unwrap_or_else(|_| "\"\"".to_string());
    let extra = extra_cleanup_js.unwrap_or("");
    let _ = dioxus::document::eval(&format!(
        r#"
        (() => {{
            const mapId = {id_json};
            const maps = window.leafletMaps || new Map();
            if (maps.has(mapId)) {{
                maps.get(mapId).remove();
                maps.delete(mapId);
            }}
            {extra}
        }})()
        "#
    ));
}

/// Move the map immediately to `[lat, lng]` at `zoom` and optionally record
/// `window.__placesUserLocation` for OSRM directions.
pub fn set_view(id: &str, lat: f64, lng: f64, zoom: u8, update_user_location: bool) {
    let id_json = serde_json::to_string(id).unwrap_or_else(|_| "\"\"".to_string());
    let lat_json = serde_json::to_string(&lat).unwrap_or_else(|_| "0".to_string());
    let lng_json = serde_json::to_string(&lng).unwrap_or_else(|_| "0".to_string());
    let user_loc_js = if update_user_location {
        format!("window.__placesUserLocation = {{ lat: {lat_json}, lng: {lng_json} }};")
    } else {
        String::new()
    };
    let _ = dioxus::document::eval(&format!(
        r#"
        (() => {{
            const maps = window.leafletMaps || new Map();
            const map = maps.get({id_json});
            if (map) {{ map.setView([{lat_json}, {lng_json}], {zoom}); }}
            {user_loc_js}
        }})()
        "#
    ));
}

/// Smoothly fly the map to `[lat, lng]`, record `window.__placesUserLocation`,
/// and display/move the pulsing blue user-location dot.
pub async fn fly_to_user_location(id: &str, lat: f64, lng: f64, zoom: u8) {
    let id_json = serde_json::to_string(id).unwrap_or_else(|_| "\"\"".to_string());
    let lat_json = serde_json::to_string(&lat).unwrap_or_else(|_| "0".to_string());
    let lng_json = serde_json::to_string(&lng).unwrap_or_else(|_| "0".to_string());
    let _ = dioxus::document::eval(&format!(
        r#"
        (() => {{
            const maps = window.leafletMaps || new Map();
            const map = maps.get({id_json});
            if (!map) return;
            map.flyTo([{lat_json}, {lng_json}], {zoom}, {{ duration: 1.5 }});
            window.__placesUserLocation = {{ lat: {lat_json}, lng: {lng_json} }};
            if (!window.__placesUserDot) {{
                const pulseIcon = L.divIcon({{
                    html: '<div style="width:20px;height:20px;position:relative;"><div style="position:absolute;inset:0;border-radius:50%;background:rgba(59,130,246,0.3);animation:__pulse 2s infinite;"></div><div style="position:absolute;top:6px;left:6px;width:8px;height:8px;border-radius:50%;background:#3b82f6;border:2px solid #fff;"></div></div><style>@keyframes __pulse{{0%{{transform:scale(1);opacity:1}}100%{{transform:scale(3);opacity:0}}}}</style>',
                    className: '',
                    iconSize: [20, 20],
                    iconAnchor: [10, 10]
                }});
                window.__placesUserDot = L.marker([{lat_json}, {lng_json}], {{ icon: pulseIcon, zIndexOffset: 1000 }}).addTo(map);
            }} else {{
                window.__placesUserDot.setLatLng([{lat_json}, {lng_json}]);
            }}
        }})()
        "#
    ))
    .await;
}

/// Clear marker (and optionally polyline) layers from the given Leaflet map.
pub async fn clear_markers(id: &str, preserve_user_dot: bool, clear_polylines: bool) {
    let id_json = serde_json::to_string(id).unwrap_or_else(|_| "\"\"".to_string());
    let marker_check = if preserve_user_dot {
        "if (layer instanceof L.Marker && layer !== window.__placesUserDot) map.removeLayer(layer);"
    } else {
        "if (layer instanceof L.Marker) map.removeLayer(layer);"
    };
    let poly_check = if clear_polylines {
        "if (layer instanceof L.Polyline) map.removeLayer(layer);"
    } else {
        ""
    };
    let _ = dioxus::document::eval(&format!(
        r#"
        (() => {{
            const maps = window.leafletMaps || new Map();
            const map = maps.get({id_json});
            if (!map) return;
            map.eachLayer(layer => {{
                {marker_check}
                {poly_check}
            }});
        }})()
        "#
    ))
    .await;
}

/// Replace all standard Leaflet markers on the map and optionally fit bounds.
pub async fn set_simple_markers(
    id: &str,
    markers: &[SimpleMarker],
    fit_bounds_padding: Option<u32>,
) -> Result<(), String> {
    let id_json = serde_json::to_string(id).map_err(|e| e.to_string())?;
    let markers_json = serde_json::to_string(markers).map_err(|e| e.to_string())?;
    let fit_js = match fit_bounds_padding {
        Some(pad) => format!("map.fitBounds(bounds, {{ padding: [{pad}, {pad}] }});"),
        None => String::new(),
    };
    let _ = dioxus::document::eval(&format!(
        r#"
        (() => {{
            const maps = window.leafletMaps || new Map();
            const map = maps.get({id_json});
            if (!map) return;
            const markers = {markers_json};
            if (markers.length === 0) return;
            const bounds = L.latLngBounds();
            markers.forEach(m => {{
                L.marker([m.lat, m.lng]).addTo(map).bindPopup(m.popup);
                bounds.extend([m.lat, m.lng]);
            }});
            {fit_js}
        }})()
        "#
    ))
    .await;
    Ok(())
}

/// Replace the RainViewer radar tile overlay stored in `window.leafletRadarLayers`.
pub async fn set_radar_tile_layer(id: &str, tile_url: &str, opacity: f64) {
    let id_json = serde_json::to_string(id).unwrap_or_else(|_| "\"\"".to_string());
    let url_json = serde_json::to_string(tile_url).unwrap_or_else(|_| "\"\"".to_string());
    let opacity_json = serde_json::to_string(&opacity).unwrap_or_else(|_| "0.65".to_string());
    let _ = dioxus::document::eval(&format!(
        r#"
        (() => {{
            const maps = window.leafletMaps || new Map();
            const layers = window.leafletRadarLayers = window.leafletRadarLayers || new Map();
            const map = maps.get({id_json});
            if (!map) return;
            const old = layers.get({id_json});
            if (old) map.removeLayer(old);
            const radar = L.tileLayer({url_json}, {{
                opacity: {opacity_json},
                zIndex: 10
            }}).addTo(map);
            layers.set({id_json}, radar);
        }})()
        "#
    ))
    .await;
}

/// Read (and optionally clear) a viewport snapshot stored at `window[key]`.
pub async fn poll_viewport(key: &str, consume: bool) -> Option<ViewportSnapshot> {
    let key_json = serde_json::to_string(key).ok()?;
    let clear_stmt = if consume {
        format!("window[{key_json}] = null;")
    } else {
        String::new()
    };
    let raw: String = dioxus::document::eval(&format!(
        "var v = window[{key_json}]; {clear_stmt} return v ? JSON.stringify(v) : 'null';"
    ))
    .join()
    .await
    .unwrap_or_default();
    if raw.is_empty() || raw == "null" {
        return None;
    }
    serde_json::from_str::<ViewportSnapshot>(&raw).ok()
}

/// Atomically consume `window.__placesRouteInfo` if a directions route completed.
pub async fn poll_route_info() -> Option<RouteInfoSnapshot> {
    let raw: String = dioxus::document::eval(
        "var r = window.__placesRouteInfo; window.__placesRouteInfo = null; return r ? JSON.stringify(r) : 'null';",
    )
    .join()
    .await
    .unwrap_or_default();
    if raw.is_empty() || raw == "null" {
        return None;
    }
    let info: serde_json::Value = serde_json::from_str(&raw).ok()?;
    Some(RouteInfoSnapshot {
        distance_km: info["distance_km"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0.0),
        duration_min: info["duration_min"]
            .as_str()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0.0),
        dest_name: info["dest_name"].as_str().unwrap_or("").to_string(),
        dest_lat: info["dest_lat"].as_f64().unwrap_or(0.0),
        dest_lng: info["dest_lng"].as_f64().unwrap_or(0.0),
    })
}

/// Clear the active OSRM route overlay for the given map container.
pub fn clear_route(id: &str) {
    let id_json = serde_json::to_string(id).unwrap_or_else(|_| "\"\"".to_string());
    let _ = dioxus::document::eval(&format!(
        "if (window.__clearRouteFor) window.__clearRouteFor({id_json});"
    ));
}

/// Delegated `.dir-btn` click listener for popups inside a map container.
/// Reads `data-lat`, `data-lng`, `data-name` from the button's `dataset` so
/// place names are never interpolated into inline JS handlers.
pub fn delegated_directions_listener_js(id_json: &str, color: &str) -> String {
    let color_json = serde_json::to_string(color).unwrap_or_else(|_| "\"#7c3aed\"".to_string());
    format!(
        r#"map.getContainer().addEventListener('click', function(e) {{
            const btn = e.target.closest('.dir-btn');
            if (btn) {{
                window.__requestDirectionsFor({id_json}, parseFloat(btn.dataset.lat), parseFloat(btn.dataset.lng), btn.dataset.name, {color_json});
            }}
        }});"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shared JS snippets are substituted as named `format!()` arguments,
    /// whose values are NOT brace-unescaped — doubled braces would leak
    /// literal `{{`/`}}` into evaluated JS.
    #[test]
    fn shared_js_constants_have_no_doubled_braces() {
        for snippet in [ESCAPE_HTML_JS, POPUP_STYLE_JS, DIRECTIONS_HELPERS_JS] {
            assert!(!snippet.contains("{{"));
            assert!(!snippet.contains("}}"));
        }
    }

    #[test]
    fn build_init_map_js_escapes_container_id_and_emits_single_braces() {
        let cfg = MapInitConfig {
            lat: 39.5,
            lng: -98.35,
            zoom: 4,
            min_zoom: Some(3),
            max_zoom: Some(19),
            zoom_control: false,
            attribution_control: false,
            tile_preset: TilePreset::CartoDark,
            dark_popups: true,
            enable_directions: true,
            viewport_key: Some("__deflockViewport"),
            seed_initial_viewport: true,
            extra_init_js: None,
        };
        let js = build_init_map_js("map-\"quoted\"", &cfg);
        assert!(js.contains(r#"const mapId = "map-\"quoted\"";"#));
        assert!(js.contains("__deflockViewport"));
        assert!(js.contains("__requestDirectionsFor"));
        assert!(!js.contains("{{"));
        assert!(!js.contains("}}"));
    }

    #[test]
    fn delegated_directions_listener_quotes_id_and_color() {
        let js = delegated_directions_listener_js(r#""places-map-1-0""#, "#7c3aed");
        assert!(js.contains("map.getContainer().addEventListener('click'"));
        assert!(js.contains("btn.dataset.name"));
        assert!(js.contains(r#"__requestDirectionsFor("places-map-1-0","#));
        assert!(js.contains(r##""#7c3aed""##));
    }
}
