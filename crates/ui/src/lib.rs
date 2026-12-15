//! Shared accessible UI primitives for nostr.blue.
//!
//! Zero dependency on Nostr protocol, client stores, or app routing so any
//! workspace vertical crate can depend on `nostrblue-ui` without cycles.

pub mod action_menu;
pub mod confirm_modal;
pub mod modal;
pub mod overlay;
pub mod popover;
pub mod sheet;
pub mod toast;
pub mod use_stale_guard;

pub use action_menu::{ActionMenuPanel, ActionMenuTrigger, MENU_ITEM_CLASS};
pub use confirm_modal::ConfirmModal;
pub use modal::{DialogDescription, DialogTitle, Modal, ModalAnchor, ModalBody, ModalFooter, ModalHeader, ModalSize};
pub use overlay::{use_focus_return, use_overlay, Overlay, OverlayShown};
pub use popover::{FullScreenLoading, PopoverBackdrop};
pub use sheet::{
    Sheet, SheetClose, SheetContent, SheetDescription, SheetFooter, SheetHeader, SheetSide,
    SheetTitle,
};
pub use toast::{show_queued_toast, ToastProvider};
pub use use_stale_guard::{use_stale_guard, StaleGuard};
