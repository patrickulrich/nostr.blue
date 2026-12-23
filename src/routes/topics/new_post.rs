//! Topic New Post Page (Kind 1111 / Topic thread).
//!
//! Modernized on `ComposerShell` with `CreateAction::Topic` orb header and
//! unified `HAS_SIGNER` gate.

use crate::components::{ComposerCard, ComposerShell, ComposerWidth, TopicPostComposer};
use crate::routes::Route;
use crate::stores::create_menu_store::CreateAction;
use dioxus::prelude::*;

#[component]
pub fn TopicNewPost() -> Element {
    let nav = navigator();

    rsx! {
        ComposerShell {
            action: Some(CreateAction::Topic),
            title: "New Topic Post".to_string(),
            subtitle: Some("Publish a post into any Nostr topic feed".to_string()),
            width: ComposerWidth::Compact,
            back_route: Some(Route::TopicsHome {}),
            ComposerCard {
                TopicPostComposer {
                    on_success: move |_event_id: String| {
                        nav.push(Route::TopicsHome {});
                    },
                }
            }
        }
    }
}
