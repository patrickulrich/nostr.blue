use crate::platform::map::{BasemapStyle, MapViewport};
use nostrblue_services_api::routing::{Provider, RouteProfile};
use serde::{Deserialize, Serialize};
use std::cell::Cell;

// Only the last viewport is cached. Routes, selection and GPS belong to the mounted page.
thread_local! {static LAST_VIEW:Cell<Option<MapViewport>>=const{Cell::new(None)};}
pub fn remember(view: MapViewport) {
    LAST_VIEW.set(Some(view))
}
pub fn last_view() -> Option<MapViewport> {
    LAST_VIEW.get()
}
pub fn clear() {
    LAST_VIEW.set(None)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MapLayer {
    Places,
    BtcMap,
    Deflock,
    Events,
    Radar,
    Scripture,
    Notes,
    Shop,
    Mostro,
    // Extension point reserved for future NIP-CC `Geocache` layer (`/geocache`).
}

impl MapLayer {
    #[allow(clippy::match_like_matches_macro)]
    pub fn available(self) -> bool {
        match self {
            Self::Places | Self::BtcMap | Self::Deflock => cfg!(feature = "places"),
            Self::Radar => cfg!(feature = "weather"),
            Self::Scripture => cfg!(feature = "scripture"),
            Self::Shop => cfg!(feature = "marketplace"),
            Self::Mostro => cfg!(feature = "mostro"),
            _ => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MapSettings {
    pub basemap: BasemapStyle,
    pub active_layers: Vec<MapLayer>,
    pub profile: RouteProfile,
    pub routing: Provider,
    pub routing_url: String,
    pub radar_url: String,
    pub btcmap_url: String,
    pub deflock_url: String,
}
impl Default for MapSettings {
    fn default() -> Self {
        Self {
            basemap: BasemapStyle::Auto,
            active_layers: if cfg!(feature = "places") {
                vec![MapLayer::Places, MapLayer::BtcMap]
            } else {
                vec![]
            },
            profile: RouteProfile::Driving,
            routing: Provider::Valhalla,
            routing_url: String::new(),
            radar_url: String::new(),
            btcmap_url: String::new(),
            deflock_url: String::new(),
        }
    }
}
impl MapSettings {
    pub fn replace_available(&mut self, layers: Vec<MapLayer>) {
        self.active_layers.retain(|l| !l.available());
        self.active_layers
            .extend(layers.into_iter().filter(|l| l.available()));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_vs_empty() {
        assert_eq!(
            serde_json::from_str::<MapSettings>("{}").unwrap(),
            MapSettings::default()
        );
        assert!(
            serde_json::from_str::<MapSettings>(r#"{"active_layers":[]}"#)
                .unwrap()
                .active_layers
                .is_empty()
        );
        assert_eq!(
            serde_json::from_str::<crate::stores::sidebar_store::SidebarItem>(r#""deflock""#)
                .unwrap(),
            crate::stores::sidebar_store::SidebarItem::Maps
        );
    }
}
