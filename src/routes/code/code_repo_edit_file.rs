//! `/code/repo/:naddr/edit/:git_ref/*path`: edit a file of the repository.
use crate::components::code::CodeFileForm;
use dioxus::prelude::*;

/// Edit the file at `path`, as of `git_ref`.
#[component]
pub fn CodeRepoEditFile(naddr: String, git_ref: String, path: Vec<String>) -> Element {
    rsx! {
        CodeFileForm { naddr, git_ref: Some(git_ref), path }
    }
}
