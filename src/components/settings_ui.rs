//! Root `Route`-typed wrapper around [`nostrblue_shared_ui::components::settings_ui`].
//!
//! Vertical crates use `nostrblue_shared_ui::components::settings_ui` directly
//! with `NavigationTarget`, while root `/settings/*` views pass `Route`.

use crate::routes::Route;
use dioxus::prelude::*;
use nostrblue_shared_ui::components::settings_ui as shared;

#[allow(unused_imports)]
pub use shared::{
    SegmentedChoice, SettingsCountBadge, SettingsSectionCard, SettingsSegmentedRow,
    SettingsStatusPill, SettingsToggleRow, SettingsTone,
};

#[component]
pub fn SettingsPageHeader(
    title: String,
    #[props(default)] subtitle: Option<String>,
    #[props(default)] icon: Option<Element>,
    #[props(default)] back_to: Option<Route>,
    #[props(default)] right: Option<Element>,
) -> Element {
    rsx! {
        shared::SettingsPageHeader {
            title,
            subtitle,
            icon,
            back_to: back_to.map(|r| NavigationTarget::Internal(r.to_string())),
            right,
        }
    }
}

#[component]
pub fn SettingsNavRow(
    to: Route,
    title: String,
    #[props(default)] subtitle: Option<String>,
    #[props(default)] icon: Option<Element>,
    #[props(default)] tone: SettingsTone,
    #[props(default)] badge: Option<String>,
    #[props(default)] badge_tone: SettingsTone,
) -> Element {
    rsx! {
        shared::SettingsNavRow {
            to: NavigationTarget::Internal(to.to_string()),
            title,
            subtitle,
            icon,
            tone,
            badge,
            badge_tone,
        }
    }
}
