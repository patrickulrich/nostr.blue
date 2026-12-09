//! `/code/repo/:naddr/new-file`: create a file of the repository.
use crate::components::code::CodeFileForm;
use dioxus::prelude::*;

/// Create a file whose path the reader types.
#[component]
pub fn CodeRepoNewFile(naddr: String) -> Element {
    rsx! {
        CodeFileForm { naddr }
    }
}
