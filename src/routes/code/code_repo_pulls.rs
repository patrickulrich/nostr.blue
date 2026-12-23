//! Repository Pull Requests Page
//!
//! View pull requests for a repository with filtering by status, search, and labels.
use crate::components::code::item_list_view::{CodeItemListView, ItemKind};
use crate::components::code::page_header::{CodeHeaderAction, CodeIcon};
use crate::components::code::{CodePageHeader, CodePullRow, RepoTabNav};
use crate::hooks::use_code_item_list;
use crate::routes::Route;
use crate::services::git_hosting::fetch_repo_prs;
use crate::stores::auth_store;
use crate::utils::nip34::decode_naddr;
use dioxus::prelude::*;

/// Repository pull requests page component
#[component]
pub fn CodeRepoPulls(naddr: String) -> Element {
    let list = use_code_item_list(&naddr, |naddr| async move { fetch_repo_prs(&naddr).await });
    let loading = *list.loading.read();
    let count = list.items.read().len();
    let is_owner = auth_store::get_pubkey()
        .zip(decode_naddr(&naddr).ok())
        .is_some_and(|(pk, coord)| pk.eq_ignore_ascii_case(&coord.public_key.to_hex()));
    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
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
                is_owner,
            }
            div { class: "max-w-5xl mx-auto p-3 sm:p-4",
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
}
