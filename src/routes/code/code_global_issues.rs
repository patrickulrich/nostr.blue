//! Global Issues Dashboard
//!
//! Cross-repository view of all issues relevant to the current user.
//! Shows issues created by, assigned to, or mentioning the user.
use crate::components::code::item_list_view::{CodeGlobalListView, ItemKind};
use crate::components::{ApiAuthRequiredState, CodeIssueRow};
use crate::hooks::use_code_global_list;
use crate::routes::Route;
use crate::services::git_hosting::{fetch_issues_assigned_to, fetch_user_issues};
use crate::stores::auth_store;
use dioxus::prelude::*;

#[component]
pub fn CodeGlobalIssues() -> Element {
    // The list's hooks come before the sign-in gate: a reader who signs in
    // while the page is open re-renders it, and the hooks must be the same
    // ones in the same order.
    let list = use_code_global_list(
        |public_key, limit| async move { fetch_user_issues(&public_key, limit).await },
        |public_key, limit| async move { fetch_issues_assigned_to(&public_key, limit).await },
    );

    if !auth_store::AUTH_STATE.read().is_authenticated {
        return rsx! {
            ApiAuthRequiredState {
                description: Some("Connect with your Nostr identity to view your issues.".to_string()),
                back_to: Some(Route::CodeHome {}),
                back_label: "Back to Code".to_string(),
            }
        };
    }

    rsx! {
        div { class: "min-h-screen",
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
