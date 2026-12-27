pub mod home;
pub mod map;

pub use home::PlacesHome;
pub use map::PlacesMap;

pub mod detail;
pub mod guides;
pub use detail::OsmPlace;
pub use guides::PlaceGuide;
pub fn osm_route(osm: &nostrblue_protocol::places::OsmId) -> crate::route_paths::RoutePath {
    let raw = osm.to_string();
    let (kind, id) = raw[4..].split_once(':').expect("canonical OSM identity");
    crate::route_paths::osm_place(kind, id.parse().expect("validated OSM ID"))
}

use crate::{
        services::places::{self, Place},
};
pub fn place_route(p: &Place) -> crate::route_paths::RoutePath {
    if p.pubkey.is_empty()
        && let Some(id) = p.osm()
    {
        return osm_route(&id);
    }
    crate::route_paths::address(&(places::place_naddr(&p.pubkey, &p.d_tag)))
}
const BUTTON: &str =
    "rounded-xl bg-secondary hover:bg-accent px-3 py-2 text-sm font-medium whitespace-nowrap";
const ACTION: &str = "rounded-xl bg-primary text-primary-foreground px-3 py-2 text-sm font-medium disabled:opacity-50";
const FIELD: &str = "rounded-xl bg-background border border-border px-3 py-2 min-w-0 text-sm";
