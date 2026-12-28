pub mod emoji_store;
pub mod i18n;
pub mod incoming_share;
pub mod mention_mru;
pub mod notices;
pub mod online_status;
pub mod settings_store;
pub mod sync_store;
pub mod theme_store;

pub mod sidebar_store {
    pub use crate::prefs_types::Nip78LoadState;
}

use dioxus::prelude::{GlobalSignal, Signal};

/// One-shot creation intent dispatched by the global `+` launcher when a
/// create action opens an in-hub modal or composer panel instead of navigating
/// to a dedicated composer route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CreateModalIntent {
    List,
    Place,
    Attestation,
    WebBookmark,
    DirectMessage,
}

/// Pending one-shot create-modal intent consumed by the owning hub route.
pub static PENDING_CREATE_MODAL: GlobalSignal<Option<CreateModalIntent>> = Signal::global(|| None);

/// True while a full-screen Video / Verts viewer owns the top chrome header.
pub static VIDEO_CUSTOM_HEADER_ACTIVE: GlobalSignal<bool> = Signal::global(|| false);

/// True while the Verts mobile sheet overlay is open (closed first on Escape / Android Back).
pub static VERTS_OVERLAY_OPEN: GlobalSignal<bool> = Signal::global(|| false);
