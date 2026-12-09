//! Repository Pull Requests Page
//!
//! View pull requests for a repository with filtering by status, search, and labels.
use crate::components::code::item_list_view::{CodeItemListView, ItemKind};
use crate::components::code::page_header::{CodeHeaderAction, CodeIcon};
use crate::components::code::{CodePageHeader, CodePullRow, RepoTabNav};
use crate::hooks::use_code_item_list;
use crate::routes::Route;
use crate::services::git_hosting::fetch_repo_prs;
use dioxus::prelude::*;

/// Repository pull requests page component
#[component]
pub fn CodeRepoPulls(naddr: String) -> Element {
    let list = use_code_item_list(&naddr, |naddr| async move { fetch_repo_prs(&naddr).await });
    let loading = *list.loading.read();
    let count = list.items.read().len();
    rsx! {
        div { class: "min-h-screen",
            CodePageHeader {
                back_to: Route::AddressViewer { address: naddr.clone() },
                back_label: "Back to repository".to_string(),
                title: "Pull Requests".to_string(),
                icon: CodeIcon::PullRequest,
                subtitle: (!loading).then(|| format!("{count} pull requests")),
                action: Some(CodeHeaderAction {
                    label: "New PR".to_string(),
                    to: Route::CodePullNew { naddr: naddr.clone() },
                }),
            }
            RepoTabNav {
                naddr: naddr.clone(),
                active_tab: "pulls".to_string(),
                pr_count: Some(count as u32),
            }
            div { class: "p-4" },
                CodeItemListView {
                    kind: ItemKind::PullRequests,
                    filters: list.filters,
                    loading,
                    error: list.error.read().clone(),
                    any: count > 0,
                    shown: list.filtered.read().len(),
                    reload: list.reload,
                    for pull in list.filtered.read().iter() {
                        CodePullRow { key: "{pull.event_id}", pr: pull.clone() }
                    }
                }
        }
    }
}
