use crate::components::VideoComposerForm;
use dioxus::prelude::*;

/// `/videos/verts/new` — a short: a portrait video for the vertical feed.
#[component]
pub fn VideoNewPortrait() -> Element {
    rsx! {
        VideoComposerForm { portrait: true }
    }
}
