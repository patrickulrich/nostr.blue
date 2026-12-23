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

/// Pluggable metadata descriptor for map overlays on `/maps` and `/places`.
///
/// New spatial verticals (such as future NIP-CC `/geocache` caches) register
/// a [`MapLayer`] variant and append a [`MapLayerDescriptor`] entry here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MapLayerDescriptor {
    pub layer: MapLayer,
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

pub const MAP_LAYER_SLOTS: &[MapLayerDescriptor] = &[
    MapLayerDescriptor {
        layer: MapLayer::Places,
        id: "places",
        label: "Places",
        description: "Nostr GeoJSON places (kind 37515) & local businesses",
    },
    MapLayerDescriptor {
        layer: MapLayer::BtcMap,
        id: "btcmap",
        label: "Bitcoin Merchants",
        description: "Verified circular-economy Bitcoin merchants",
    },
    MapLayerDescriptor {
        layer: MapLayer::Events,
        id: "events",
        label: "Events",
        description: "Geotagged NIP-52 calendar meetups & dinners",
    },
    MapLayerDescriptor {
        layer: MapLayer::Shop,
        id: "shop",
        label: "Marketplace",
        description: "Local stall listings & physical storefronts",
    },
    MapLayerDescriptor {
        layer: MapLayer::Deflock,
        id: "deflock",
        label: "Surveillance Cameras",
        description: "Community-mapped ALPR cameras",
    },
    MapLayerDescriptor {
        layer: MapLayer::Radar,
        id: "radar",
        label: "Weather Radar",
        description: "Live precipitation overlay",
    },
    MapLayerDescriptor {
        layer: MapLayer::Scripture,
        id: "scripture",
        label: "Scripture Sites",
        description: "Historical & biblical geography pins",
    },
    MapLayerDescriptor {
        layer: MapLayer::Notes,
        id: "notes",
        label: "Geotagged Notes",
        description: "Public notes & check-ins carrying geohash tags",
    },
    MapLayerDescriptor {
        layer: MapLayer::Mostro,
        id: "mostro",
        label: "P2P Orders",
        description: "Local peer-to-peer Bitcoin trade liquidity",
    },
];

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

/// Return all map layer slots compiled into the active feature build.
#[allow(dead_code)]
pub fn available_layer_slots() -> Vec<&'static MapLayerDescriptor> {
    MAP_LAYER_SLOTS
        .iter()
        .filter(|slot| slot.layer.available())
        .collect()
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
