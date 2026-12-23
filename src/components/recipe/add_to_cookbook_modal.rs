//! Add to Cookbook Modal (Unified §15 Pinboards Wrapper)
//!
//! Delegates Cookbook saving directly to the unified `PinToBoardModal` pre-scoped
//! to `BoardDomainId::Cookbook` so Cookbooks and Pinboards share one canonical UX.
use crate::components::board::item_selector::PinToBoardModal;
use crate::stores::pin_boards_store::{
    canonicalize_coordinate, BoardDomainId, PinContentType, PinReference,
};
use dioxus::prelude::*;

#[component]
pub fn AddToCookbookModal(
    /// The recipe's naddr or canonical coordinate (`30023:<pk>:<d>`) to pin
    recipe_naddr: String,
    /// Optional recipe title for display
    #[props(default)]
    recipe_title: Option<String>,
    /// Optional recipe cover image
    #[props(default)]
    recipe_image: Option<String>,
    on_close: EventHandler<()>,
) -> Element {
    let address = canonicalize_coordinate(&recipe_naddr).unwrap_or(recipe_naddr);
    rsx! {
        PinToBoardModal {
            reference: PinReference::Coordinate {
                address,
                relay_hint: None,
            },
            content_type: PinContentType::Recipe,
            title: recipe_title,
            image: recipe_image,
            domain_preset: Some(BoardDomainId::Cookbook),
            on_close,
        }
    }
}
