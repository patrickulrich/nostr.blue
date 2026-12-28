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
    fn resolve_wire(&self, dark: bool) -> Result<ResolvedWireStyle, String> {
        if let Self::OfflinePack(pack_id) = self {
            let resolver = OFFLINE_PACK_RESOLVER
                .get()
                .ok_or_else(|| "Offline map storage is not initialized.".to_string())?;
            let url = resolver(pack_id)?;
            return Ok(ResolvedWireStyle::OfflineUrl(url));
        }
        if crate::http::is_full_proxy_active() {
            return Err(
                "Online map tiles are disabled while the full proxy is active. Select an offline map pack to browse offline."
                    .into(),
            );
        }
        match self {
            Self::Auto => Ok(if dark {
                ResolvedWireStyle::Dark
            } else {
                ResolvedWireStyle::Liberty
            }),
            Self::Dark => Ok(ResolvedWireStyle::Dark),
            Self::Fiord => Ok(ResolvedWireStyle::Fiord),
            Self::Positron => Ok(ResolvedWireStyle::Positron),
            Self::Liberty => Ok(ResolvedWireStyle::Liberty),
            Self::Bright => Ok(ResolvedWireStyle::Bright),
            Self::Osm => Ok(ResolvedWireStyle::Osm),
            Self::Custom(url) => {
                crate::http::validate_outbound_url(url, false)?;
                Ok(ResolvedWireStyle::Custom(url.clone()))
            }
            Self::OfflinePack(_) => unreachable!(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
struct WireMapConfig {
    center: Point,
    zoom: u8,
    style: ResolvedWireStyle,
    dark: bool,
    interactive: bool,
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
        let wire = WireMapConfig {
            center: cfg.center,
            zoom: cfg.zoom,
            style: cfg.style.resolve_wire(dark)?,
            dark,
            interactive: cfg.interactive,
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
        self.send(
            "style",
            json!({ "style": style.resolve_wire(dark)?, "dark": dark }),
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
