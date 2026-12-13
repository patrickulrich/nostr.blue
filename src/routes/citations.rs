use crate::components::viewers::citation_viewer::CitationsHome as CitationsHomeViewer;
use dioxus::prelude::*;

#[component]
pub fn CitationsHome() -> Element {
    rsx! { CitationsHomeViewer {} }
}
