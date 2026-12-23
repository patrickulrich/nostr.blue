//! Board and pin components (NBIP-01 §15)
//!
//! Shared primitives for Pinboards (`kind 30067`), Pins (`kind 39067`),
//! O(1) `PinSaveButton`, split-pane `PinDetailModal`, and `DomainBoardsRail`.
pub mod card;
pub mod domain_boards_rail;
pub mod item_card;
pub mod item_selector;
pub mod pin_detail_modal;
pub mod pin_menu;
pub mod pin_save_button;
pub mod pinned_notes_carousel;
pub mod slideover;
pub mod trip_board_panel;

pub use card::{HashtagBadge, PinBoardCard, PinBoardCardCompact, PinBoardGrid, PinBoardMosaicGrid};
pub use domain_boards_rail::DomainBoardsRail;
pub use item_card::{PinCard, PinCardMosaicSkeleton, PinGrid, PinMosaicGrid};
pub use pin_detail_modal::PinDetailModal;
pub use pin_menu::{PinMenu, PinToBoardRequest};
pub use pin_save_button::PinSaveButton;
pub use pinned_notes_carousel::PinnedNotesCarousel;
pub use slideover::BoardSlideover;
