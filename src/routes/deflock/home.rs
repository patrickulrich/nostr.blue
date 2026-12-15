use crate::components::deflock::map_container::DeflockMapContainer;
use crate::stores::nostr_client;
use dioxus::prelude::*;

#[component]
pub fn DeflockHome() -> Element {
    rsx! {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            crate::components::FullScreenLoading {}
        } else {
            DeflockMapContainer {}
        }
    }
}
