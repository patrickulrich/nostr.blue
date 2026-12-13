use crate::components::VideoComposerForm;
use dioxus::prelude::*;

/// `/videos/new` — a landscape video.
#[component]
pub fn VideoNewLandscape() -> Element {
    rsx! {
        VideoComposerForm { portrait: false }
    }
}
