use crate::{
    routes::MapQuery,
    stores::map_store::MapLayer,
};
use dioxus::prelude::*;
#[component]
pub fn PlacesMap() -> Element {
    let nav = navigator();
    use_effect(move || {
        nav.replace(crate::route_paths::maps_with_query(&(MapQuery::layers(vec![MapLayer::Places, MapLayer::BtcMap]))));
    });
    rsx! {}
}
