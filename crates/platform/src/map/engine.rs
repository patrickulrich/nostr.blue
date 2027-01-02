//! The renderer owns its DOM and never receives executable caller-provided strings.
use dioxus::prelude::*;
use nostrblue_protocol::places::{Bounds, Point};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::OnceLock;

type OfflinePackResolver = fn(&str) -> Result<String, String>;
static OFFLINE_PACK_RESOLVER: OnceLock<OfflinePackResolver> = OnceLock::new();

/// Register the application callback that turns an offline map pack ID into a
/// local loopback HTTP URL (native) or `nb-opfs://<id>` URI (web).
pub fn register_offline_pack_resolver(resolver: OfflinePackResolver) {
    let _ = OFFLINE_PACK_RESOLVER.set(resolver);
}

#[derive(Default, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BasemapStyle {
    #[default]
    Auto,
    Dark,
    Fiord,
    Positron,
    Liberty,
    Bright,
    Osm,
    Custom(String),
    OfflinePack(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum ResolvedWireStyle {
    Dark,
    Fiord,
    Positron,
    Liberty,
    Bright,
    Osm,
    Custom(String),
    #[serde(rename = "offline_url")]
    OfflineUrl(String),
}

impl BasemapStyle {
    fn resolve_wire_with_proxy(
        &self,
        dark: bool,
        full_proxy_active: bool,
    ) -> Result<(ResolvedWireStyle, bool), String> {
        if let Self::OfflinePack(pack_id) = self {
            let resolver = OFFLINE_PACK_RESOLVER
                .get()
                .ok_or_else(|| "Offline map storage is not initialized.".to_string())?;
            let url = resolver(pack_id)?;
            return Ok((ResolvedWireStyle::OfflineUrl(url), full_proxy_active));
        }
        if full_proxy_active {
            return Err(
                "Online map tiles are disabled while the full proxy is active. Select an offline map pack to browse offline."
                    .into(),
            );
        }
        let style = match self {
            Self::Auto => {
                if dark {
                    ResolvedWireStyle::Dark
                } else {
                    ResolvedWireStyle::Liberty
                }
            }
            Self::Dark => ResolvedWireStyle::Dark,
            Self::Fiord => ResolvedWireStyle::Fiord,
            Self::Positron => ResolvedWireStyle::Positron,
            Self::Liberty => ResolvedWireStyle::Liberty,
            Self::Bright => ResolvedWireStyle::Bright,
            Self::Osm => ResolvedWireStyle::Osm,
            Self::Custom(url) => {
                crate::http::validate_outbound_url(url, false)?;
                ResolvedWireStyle::Custom(url.clone())
            }
            Self::OfflinePack(_) => unreachable!(),
        };
        Ok((style, false))
    }

    fn resolve_wire(&self, dark: bool) -> Result<(ResolvedWireStyle, bool), String> {
        self.resolve_wire_with_proxy(dark, crate::http::is_full_proxy_active())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
struct WireMapConfig {
    center: Point,
    zoom: u8,
    style: ResolvedWireStyle,
    dark: bool,
    interactive: bool,
    offline_only: bool,
}
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MapConfig {
    pub center: Point,
    pub zoom: u8,
    pub style: BasemapStyle,
    pub interactive: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
pub struct MapViewport {
    pub center: Point,
    pub zoom: f64,
    pub radius_km: f64,
    pub bounds: Bounds,
}
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type")]
pub enum MapJsEvent {
    Ready {
        engine: String,
    },
    Viewport(MapViewport),
    Click(Point),
    FeatureSelect {
        layer: String,
        id: String,
        props: Value,
    },
    FeatureHover {
        layer: String,
        id: String,
    },
    Navigate {
        route: String,
    },
    RequestDirections {
        lat: f64,
        lon: f64,
        name: String,
    },
    Error {
        message: String,
    },
}
#[derive(Clone, Debug, Serialize)]
pub struct GeoJsonLayerSpec {
    pub color: String,
    pub radius: u8,
    pub cluster_radius: Option<u8>,
    pub direction_property: Option<String>,
}
#[derive(Clone, Debug, Serialize)]
pub struct RasterOverlaySpec {
    pub url: String,
    pub opacity: f64,
    pub max_native_zoom: u8,
    /// Only `true` for verified user-configured private/LAN radar servers
    /// (e.g. self-hosted LibreWXR on the same origin as the configured server URL).
    #[serde(skip)]
    pub allow_private: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MapHandle(u64);
impl Default for MapHandle {
    fn default() -> Self {
        Self(super::MAP_INSTANCE_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }
}
impl MapHandle {
    pub fn id(self) -> String {
        format!("nb-map-{}", self.0)
    }
    pub async fn listen(
        self,
        cfg: MapConfig,
        dark: bool,
        handler: EventHandler<MapJsEvent>,
    ) -> Result<(), String> {
        let (style, offline_only) = cfg.style.resolve_wire(dark)?;
        let wire = WireMapConfig {
            center: cfg.center,
            zoom: cfg.zoom,
            style,
            dark,
            interactive: cfg.interactive,
            offline_only,
        };
        let mut channel = document::eval(
            r#"
 const [id,config]=await dioxus.recv();
 try {
 if (!window.nbMountMap) {
   window.nbMapLoader ??= new Promise((resolve,reject)=>{
    const script=document.createElement("script");
    script.src="/vendor/map/engine.js";
    script.onload=resolve;
    script.onerror=()=>{window.nbMapLoader=null;reject(Error("Map assets unavailable"))};
    document.head.append(script);
   });
   await window.nbMapLoader;
 }
 await window.nbMountMap(id,config,event=>dioxus.send(event));
 await window.__nbMaps.get(id)?.closed;
 }catch(e){dioxus.send({type:"Error",message:String(e)})}
 "#,
        );
        channel.send((self.id(), wire)).map_err(|e| e.to_string())?;
        while let Ok(event) = channel.recv::<MapJsEvent>().await {
            handler.call(event)
        }
        Ok(())
    }
    fn send(self, op: &str, data: impl Serialize) {
        let args = serde_json::to_string(&(self.id(), op, data)).expect("map arguments");
        document::eval(&format!(
            "const [id,op,data]={args}; window.__nbMaps?.get(id)?.command(op,data);"
        ));
    }
    pub fn destroy(self) {
        self.send("destroy", Value::Null)
    }
    pub fn fit_points(self, points: &[MapPoint]) {
        self.send(
            "fit",
            points
                .iter()
                .map(|p| [p.point.lon, p.point.lat])
                .collect::<Vec<_>>(),
        )
    }
    pub fn set_view(self, point: Point, zoom: u8) {
        self.send("view", json!([point, zoom]))
    }
    pub fn set_user_location(self, p: Option<Point>) {
        self.send("user", json!(p))
    }
    pub fn set_pin(self, p: Option<Point>) {
        self.send("pin", json!(p))
    }
    pub fn set_geohash_box(self, b: Option<Bounds>, label: &str) {
        self.send("box", json!([b, label]))
    }
    pub fn set_route_line(self, coords: &[[f64; 2]], color: &str) {
        self.send("route", json!([coords, color]))
    }
    pub fn clear_route(self) {
        self.send("route", Value::Null)
    }
    pub fn upsert_geojson_layer(self, key: &str, features: &Value, style: &GeoJsonLayerSpec) {
        self.send("layer", (key, features, style))
    }
    /// Compact transfer for large collections. Expand into GeoJSON once in the
    /// renderer instead of allocating a nested JSON tree per merchant in WASM.
    pub fn set_points(self, key: &str, points: &[MapPoint], color: &str) {
        let style = GeoJsonLayerSpec {
            color: color.into(),
            radius: 8,
            cluster_radius: Some(42),
            direction_property: None,
        };
        self.send("points", (key, points, style))
    }
    pub fn set_camera_archive(self, url: &str) -> Result<(), String> {
        crate::http::validate_outbound_url(url, false)?;
        if crate::http::is_full_proxy_active() {
            return Err("Online tiles disabled".into());
        }
        self.send("archive", url);
        Ok(())
    }
    pub fn remove_layer(self, key: &str) {
        self.send("remove", json!(key))
    }
    pub fn set_raster_overlay(self, key: &str, spec: &RasterOverlaySpec) -> Result<(), String> {
        if spec.allow_private {
            crate::http::validate_user_configured_url(&spec.url, true)?;
        } else {
            crate::http::validate_outbound_url(&spec.url, false)?;
        }
        if crate::http::is_full_proxy_active() {
            return Err("Online tiles disabled".into());
        }
        self.send("raster", json!([key, spec]));
        Ok(())
    }
    pub fn set_basemap_style(self, style: &BasemapStyle, dark: bool) -> Result<(), String> {
        let (resolved, offline_only) = style.resolve_wire(dark)?;
        self.send(
            "style",
            json!({ "style": resolved, "dark": dark, "offline_only": offline_only }),
        );
        Ok(())
    }
}

#[derive(Serialize)]
pub struct MapPoint {
    pub id: String,
    pub name: String,
    #[serde(flatten)]
    pub point: Point,
    pub highlight: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_resolver(pack_id: &str) -> Result<String, String> {
        Ok(format!("http://127.0.0.1:42424/packs/{pack_id}.pmtiles"))
    }

    #[test]
    fn full_proxy_rejects_online_basemaps_and_sets_offline_only_for_packs() {
        register_offline_pack_resolver(test_resolver);

        for online in [
            BasemapStyle::Auto,
            BasemapStyle::Dark,
            BasemapStyle::Osm,
            BasemapStyle::Custom("https://tiles.example.org/style.json".to_string()),
        ] {
            assert!(
                online.resolve_wire_with_proxy(false, true).is_err(),
                "{online:?} must be refused when full proxy is active"
            );
        }

        let (style, offline_only) = BasemapStyle::OfflinePack("world".to_string())
            .resolve_wire_with_proxy(true, true)
            .expect("offline pack allowed under full proxy");
        assert!(offline_only, "offline_only flag must be true under full proxy");
        assert!(matches!(style, ResolvedWireStyle::OfflineUrl(_)));

        let wire = WireMapConfig {
            center: Point { lat: 0.0, lon: 0.0 },
            zoom: 5,
            style,
            dark: true,
            interactive: true,
            offline_only,
        };
        let encoded = serde_json::to_value(&wire).expect("serialize WireMapConfig");
        assert_eq!(encoded.get("offline_only"), Some(&Value::Bool(true)));

        let (_, offline_when_direct) = BasemapStyle::OfflinePack("world".to_string())
            .resolve_wire_with_proxy(false, false)
            .expect("offline pack allowed without proxy");
        assert!(!offline_when_direct);

        let (osm_style, osm_offline_only) = BasemapStyle::Osm
            .resolve_wire_with_proxy(false, false)
            .expect("online style allowed without proxy");
        assert_eq!(osm_style, ResolvedWireStyle::Osm);
        assert!(!osm_offline_only);
    }
}
