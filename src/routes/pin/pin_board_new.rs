use crate::components::PinBoardForm;
use dioxus::prelude::*;

/// `/pinboards/new` — create a board.
#[component]
pub fn PinBoardNew() -> Element {
    rsx! {
        PinBoardForm { naddr: None }
    }
}

/// `/pinboards/:naddr/edit` — edit a board.
#[component]
pub fn PinBoardEdit(naddr: String) -> Element {
    rsx! {
        PinBoardForm { naddr: Some(naddr) }
    }
}
