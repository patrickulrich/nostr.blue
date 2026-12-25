//! `/videos/verts` route wrapper: consumes any 0ms `VERTS_PLAYLIST_HANDOFF`
//! seeded by `/videos`, `/profile`, or `VideoListViewer` and mounts the unified
//! [`VertsPlayer`].

use crate::components::viewers::video_viewer::VertsPlayer;
use crate::routes::Route;
use crate::stores::{nostr_client, video_store};
use dioxus::prelude::*;

#[component]
pub fn VideosVerts() -> Element {
    let handoff = use_hook(video_store::take_verts_playlist_handoff);

    rsx! {
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            crate::components::FullScreenLoading { z_class: String::new() }
        } else {
            VertsPlayer {
                handoff,
                open_panel_by_default_on_desktop: false,
                fallback_back_route: Some(Route::Videos {}),
            }
        }
    }
}
