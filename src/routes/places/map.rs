use crate::{
    routes::{MapQuery, Route},
    stores::map_store::MapLayer,
};
use dioxus::prelude::*;
#[component]
pub fn PlacesMap() -> Element {
    let nav = navigator();
    use_effect(move || {
        nav.replace(Route::Maps {
            query: MapQuery::layers(vec![MapLayer::Places, MapLayer::BtcMap]),
        });
    });
    rsx! {}
}
