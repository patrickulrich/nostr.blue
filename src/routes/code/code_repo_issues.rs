//! Repository Issues Page
//!
//! View issues for a repository with filtering by status, search, and labels.
use crate::components::code::item_list_view::{CodeItemListView, ItemKind};
use crate::components::code::page_header::{CodeHeaderAction, CodeIcon};
use crate::components::code::{CodeIssueRow, CodePageHeader, RepoTabNav};
use crate::hooks::use_code_item_list;
use crate::routes::Route;
use crate::services::git_hosting::fetch_repo_issues;
use dioxus::prelude::*;

/// Repository issues page component
#[component]
pub fn CodeRepoIssues(naddr: String) -> Element {
    let list = use_code_item_list(&naddr, |naddr| async move { fetch_repo_issues(&naddr).await });
    let loading = *list.loading.read();
    let count = list.items.read().len();
    rsx! {
        div { class: "min-h-screen",
            CodePageHeader {
                back_to: Route::AddressViewer { address: naddr.clone() },
                back_label: "Back to repository".to_string(),
                title: "Issues".to_string(),
                icon: CodeIcon::Issue,
                subtitle: (!loading).then(|| format!("{count} issues")),
                action: Some(CodeHeaderAction {
                    label: "New Issue".to_string(),
                    to: Route::CodeIssueNew { naddr: naddr.clone() },
                }),
            }
            RepoTabNav {
                naddr: naddr.clone(),
                active_tab: "issues".to_string(),
                issue_count: Some(count as u32),
            }
            div { class: "p-4" },
                CodeItemListView {
                    kind: ItemKind::Issues,
                    filters: list.filters,
                    loading,
                    error: list.error.read().clone(),
                    any: count > 0,
                    shown: list.filtered.read().len(),
                    reload: list.reload,
                    for issue in list.filtered.read().iter() {
                        CodeIssueRow { key: "{issue.event_id}", issue: issue.clone() }
                    }
                }
        }
    }
}
