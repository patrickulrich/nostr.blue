//! Marmot / MLS encrypted messaging vertical (`/marmot/*`) route wrappers and
//! coarse `wasm-split` chunk boundary (chunk #18, `module = "marmot"`).
//!
//! All `/marmot`, `/marmot/new`, `/marmot/:group_id`, `/marmot/:group_id/info`,
//! `/marmot/devices`, and embedded `/dms` Marmot conversation views dispatch
//! through [`MARMOT_LOADER`] so `nostrblue-marmot-ui` stays completely out of
//! `main.wasm`.

use std::sync::Once;

use dioxus::prelude::*;

use crate::components::lazy_vertical::LazyVerticalBoundary;

static MARMOT_CHUNK_INIT: Once = Once::new();

fn ensure_marmot_chunk_initialized() {
    MARMOT_CHUNK_INIT.call_once(|| {
        nostrblue_marmot_ui::init();
    });
}

#[derive(Clone, PartialEq)]
pub enum MarmotChunkArgs {
    DMs,
    Home,
    New,
    Group { group_id: String },
    GroupInfo { group_id: String },
    Devices,
    EmbeddedChat { group_id: String },
    ActiveCallOverlay,
}

fn render_marmot_chunk(args: MarmotChunkArgs) -> Element {
    ensure_marmot_chunk_initialized();
    match args {
        MarmotChunkArgs::DMs => rsx! { crate::routes::dms::DMs {} },
        MarmotChunkArgs::Home => rsx! { nostrblue_marmot_ui::routes::MarmotHome {} },
        MarmotChunkArgs::New => rsx! { nostrblue_marmot_ui::routes::MarmotNew {} },
        MarmotChunkArgs::Group { group_id } => {
            rsx! { nostrblue_marmot_ui::routes::MarmotChat { group_id } }
        }
        MarmotChunkArgs::GroupInfo { group_id } => {
            rsx! { nostrblue_marmot_ui::routes::MarmotInfo { group_id } }
        }
        MarmotChunkArgs::Devices => rsx! { nostrblue_marmot_ui::routes::MarmotDevices {} },
        MarmotChunkArgs::EmbeddedChat { group_id } => {
            rsx! { nostrblue_marmot_ui::routes::MarmotChatEmbedded { group_id } }
        }
        MarmotChunkArgs::ActiveCallOverlay => {
            rsx! { crate::components::ActiveCallOverlay {} }
        }
    }
}

crate::define_vertical_loader!(
    pub static MARMOT_LOADER: MarmotChunkArgs,
    module = "marmot",
    entry = render_marmot_chunk
);

#[component]
pub fn DMs() -> Element {
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Messages,
            label: Some("Messages".to_string()),
            LazyVerticalBoundary {
                loader: MARMOT_LOADER,
                args: MarmotChunkArgs::DMs,
                label: "Messages".to_string(),
            }
        }
    }
}

#[component]
pub fn MarmotHome() -> Element {
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Messages,
            label: Some("Messages".to_string()),
            LazyVerticalBoundary {
                loader: MARMOT_LOADER,
                args: MarmotChunkArgs::Home,
                label: "Marmot".to_string(),
            }
        }
    }
}

#[component]
pub fn MarmotNew() -> Element {
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Messages,
            label: Some("Messages".to_string()),
            LazyVerticalBoundary {
                loader: MARMOT_LOADER,
                args: MarmotChunkArgs::New,
                label: "New Encrypted Chat".to_string(),
            }
        }
    }
}

#[component]
pub fn MarmotGroup(group_id: String) -> Element {
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Messages,
            label: Some("Messages".to_string()),
            LazyVerticalBoundary {
                loader: MARMOT_LOADER,
                args: MarmotChunkArgs::Group { group_id },
                label: "Encrypted Chat".to_string(),
            }
        }
    }
}

#[component]
pub fn MarmotGroupInfo(group_id: String) -> Element {
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Messages,
            label: Some("Messages".to_string()),
            LazyVerticalBoundary {
                loader: MARMOT_LOADER,
                args: MarmotChunkArgs::GroupInfo { group_id },
                label: "Group Info".to_string(),
            }
        }
    }
}

#[component]
pub fn MarmotDevices() -> Element {
    rsx! {
        crate::components::PrivacyLockGate {
            scope: crate::stores::privacy_lock::LockScope::Messages,
            label: Some("Messages".to_string()),
            LazyVerticalBoundary {
                loader: MARMOT_LOADER,
                args: MarmotChunkArgs::Devices,
                label: "Marmot Devices".to_string(),
            }
        }
    }
}

#[component]
pub fn MarmotChatEmbedded(group_id: String) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: MARMOT_LOADER,
            args: MarmotChunkArgs::EmbeddedChat { group_id },
            label: "Encrypted Chat".to_string(),
            compact: true,
        }
    }
}

#[component]
pub fn ActiveCallOverlayLazy() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: MARMOT_LOADER,
            args: MarmotChunkArgs::ActiveCallOverlay,
            label: "Active Call".to_string(),
            compact: true,
        }
    }
}
