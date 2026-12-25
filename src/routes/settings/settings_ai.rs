use super::catalog::SettingsCategory;
use super::shell::SettingsShell;
use crate::components::AiSettingsPanel;
use crate::routes::Route;
use dioxus::prelude::*;

#[component]
pub fn SettingsAi() -> Element {
    rsx! {
        SettingsShell {
            active_category: SettingsCategory::Apps,
            page_title: "AI Providers & Models".to_string(),
            page_subtitle: Some("Manage BYOK providers, API keys, local models, and chat persistence".to_string()),
            back_to: Some(Route::SettingsApps {}),
            AiSettingsPanel { headerless: true }
        }
    }
}
