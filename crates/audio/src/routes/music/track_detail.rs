use crate::components::viewers::MusicTrackViewer;
use dioxus::prelude::*;

#[component]
pub fn MusicTrackDetail(track_id: String, #[props(default)] t: Option<u64>) -> Element {
    rsx! { MusicTrackViewer { track_id, t } }
}
