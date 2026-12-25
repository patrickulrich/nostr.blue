use crate::{
    routes::{MapQuery, Route},
    stores::map_store::MapLayer,
};
use dioxus::prelude::*;
#[component]
pub fn DeflockHome() -> Element {
    let nav = navigator();
    use_effect(move || {
        nav.replace(Route::Maps {
            query: MapQuery::layers(vec![MapLayer::Deflock]),
        });
    });
    rsx! {}
}
