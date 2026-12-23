//! Code Section Reactions
//!
//! Consolidated on the shared `ReactionButton` component (NIP-25 Kind 7).
use crate::components::ReactionButton;
use crate::hooks::use_reaction;
use crate::stores::nostr_client::HAS_SIGNER;
use dioxus::prelude::*;

/// Inline reactions for code events (issues, PRs, comments, discussions).
#[component]
pub fn CodeReactions(event_id: String, event_author: String) -> Element {
    let reaction = use_reaction(event_id, event_author, None);
    let has_signer = *HAS_SIGNER.read();
    rsx! {
        div { class: "flex items-center gap-2",
            ReactionButton { reaction, has_signer }
        }
    }
}
