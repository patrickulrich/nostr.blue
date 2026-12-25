//! Global Issues Dashboard
//!
//! Cross-repository view of all issues relevant to the current user inside `CodeHubShell`.
use crate::components::code::item_list_view::{CodeGlobalListView, ItemKind};
use crate::components::code::{CodeHubShell, CodeHubTab};
use crate::components::{ApiAuthRequiredState, CodeIssueRow};
use crate::hooks::use_code_global_list;
use crate::routes::Route;
use crate::services::git_hosting::{fetch_issues_assigned_to, fetch_user_issues};
use crate::stores::auth_store;
use dioxus::prelude::*;

#[component]
pub fn CodeGlobalIssues() -> Element {
    let list = use_code_global_list(
        |public_key, limit| async move { fetch_user_issues(&public_key, limit).await },
        |public_key, limit| async move { fetch_issues_assigned_to(&public_key, limit).await },
    );

    if !auth_store::AUTH_STATE.read().is_authenticated {
        return rsx! {
            CodeHubShell { active_tab: CodeHubTab::Issues,
                ApiAuthRequiredState {
                    description: Some("Connect with your Nostr identity to view your issues.".to_string()),
                    back_to: Some(Route::CodeHome {}),
                    back_label: "Back to Code".to_string(),
                }
            }
        };
    }

    rsx! {
        CodeHubShell { active_tab: CodeHubTab::Issues,
            CodeGlobalListView {
                kind: ItemKind::Issues,
                filters: list.filters,
                loading: *list.loading.read(),
                error: list.error.read().clone(),
                shown: list.filtered.read().len(),
                for issue in list.filtered.read().iter() {
                    CodeIssueRow { key: "{issue.event_id}", issue: issue.clone() }
                }
            }
        }
    }
}
