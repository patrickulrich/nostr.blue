use crate::stores::nostr_client;
use crate::stores::relay::signals::RELAY_CONNECTED;
use dioxus::prelude::*;

use crate::components::places::map_container::PlacesMapContainer;

#[component]
pub fn PlacesMap() -> Element {
    rsx! {
        if !*nostr_client::CLIENT_INITIALIZED.read() || !*RELAY_CONNECTED.read() {
            crate::components::FullScreenLoading { message: "Connecting...".to_string() }
        } else {
            PlacesMapContainer {}
        }
    }
}
