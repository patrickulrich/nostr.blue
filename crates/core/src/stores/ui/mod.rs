pub mod emoji_store;
pub mod i18n;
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

/// True while a full-screen Video / Verts viewer owns the top chrome header.
pub static VIDEO_CUSTOM_HEADER_ACTIVE: GlobalSignal<bool> = Signal::global(|| false);

/// True while the Verts mobile sheet overlay is open (closed first on Escape / Android Back).
pub static VERTS_OVERLAY_OPEN: GlobalSignal<bool> = Signal::global(|| false);
