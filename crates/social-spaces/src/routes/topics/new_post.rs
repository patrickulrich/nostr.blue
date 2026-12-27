//! Topic New Post Page (Kind 1111 / Topic thread).
//!
//! Modernized on `ComposerShell` with `CreateAction::Topic` orb header and
//! unified `HAS_SIGNER` gate.

use crate::components::icons::HashIcon;
use crate::components::{ComposerCard, ComposerShell, ComposerWidth, TopicPostComposer};
use dioxus::prelude::*;

#[component]
pub fn TopicNewPost() -> Element {
    let nav = navigator();

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { HashIcon { class: "w-4 h-4".to_string() } }),
            action_accent: Some("bg-emerald-500/12 text-emerald-600 dark:text-emerald-400"),
            title: "New Topic Post".to_string(),
            subtitle: Some("Publish a post into any Nostr topic feed".to_string()),
            width: ComposerWidth::Compact,
            back_route: Some(crate::route_paths::topics_home().into()),
            ComposerCard {
                TopicPostComposer {
                    on_success: move |_event_id: String| {
                        nav.push(crate::route_paths::topics_home());
                    },
                }
            }
        }
    }
}
