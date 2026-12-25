//! Global Pull Requests Dashboard
//!
//! Cross-repository view of all pull requests relevant to the current user inside `CodeHubShell`.
use crate::components::code::item_list_view::{CodeGlobalListView, ItemKind};
use crate::components::code::{CodeHubShell, CodeHubTab};
use crate::components::{ApiAuthRequiredState, CodePullRow};
use crate::hooks::use_code_global_list;
use crate::routes::Route;
use crate::services::git_hosting::{fetch_prs_assigned_to, fetch_user_prs};
use crate::stores::auth_store;
use dioxus::prelude::*;

#[component]
pub fn CodeGlobalPulls() -> Element {
    let list = use_code_global_list(
        |public_key, limit| async move { fetch_user_prs(&public_key, limit).await },
        |public_key, limit| async move { fetch_prs_assigned_to(&public_key, limit).await },
    );

    if !auth_store::AUTH_STATE.read().is_authenticated {
        return rsx! {
            CodeHubShell { active_tab: CodeHubTab::Pulls,
                ApiAuthRequiredState {
                    description: Some("Connect with your Nostr identity to view your pull requests.".to_string()),
                    back_to: Some(Route::CodeHome {}),
                    back_label: "Back to Code".to_string(),
                }
            }
        };
    }

    rsx! {
        CodeHubShell { active_tab: CodeHubTab::Pulls,
            CodeGlobalListView {
                kind: ItemKind::PullRequests,
                filters: list.filters,
                loading: *list.loading.read(),
                error: list.error.read().clone(),
                shown: list.filtered.read().len(),
                for pull in list.filtered.read().iter() {
                    CodePullRow { key: "{pull.event_id}", pr: pull.clone() }
                }
            }
        }
    }
}
