use crate::components::icons::PollIcon;
use crate::components::viewers::{CommentThreadSection, ViewerShell};
use crate::components::{PollCard, ZapPollCard};
use crate::hooks::{use_comment_thread, use_fetch_event_by_id, use_mute_block_cache};
use crate::utils::nips::zap_poll::KIND_ZAP_POLL;
use dioxus::prelude::*;
use nostr_sdk::prelude::{Event as NostrEvent, Kind};

#[component]
pub fn PollViewer(noteid: String) -> Element {
    let fetch = use_fetch_event_by_id(noteid.clone(), &[1068, KIND_ZAP_POLL], "Poll not found");
    let fetch_for_thread = fetch.clone();
    let thread = use_comment_thread(use_memo(move || {
        fetch_for_thread.event().map(|event| event.id)
    }));
    let (cached_muted_posts, cached_blocked_users, cached_muted_words) = use_mute_block_cache();

    let content = fetch.event().map(|event| {
        let root = event.clone();
        let is_zap_poll = event.kind == Kind::Custom(KIND_ZAP_POLL);
        rsx! {
            div { class: "border-b border-border",
                if is_zap_poll {
                    ZapPollCard {
                        event,
                        replies_count: Some(thread.known_total()),
                    }
                } else {
                    PollCard {
                        event,
                        replies_count: Some(thread.known_total()),
                        on_comment_created: move |comment_event: NostrEvent| {
                            thread.add.call(comment_event);
                        },
                    }
                }
            }
            CommentThreadSection {
                thread,
                root: root.clone(),
                reply_root: Some(root),
                cached_muted_posts: cached_muted_posts.read().clone(),
                cached_blocked_users: cached_blocked_users.read().clone(),
                cached_muted_words: cached_muted_words.read().clone(),
            }
        }
    });
    rsx! {
        ViewerShell {
            back_to: crate::routes::Route::Polls {},
            back_label: "Back to Polls".to_string(),
            title: "Poll".to_string(),
            title_icon: Some(rsx! { PollIcon { class: "w-4 h-4 text-primary shrink-0".to_string() } }),
            what: "poll".to_string(),
            not_found_picture: String::new(),
            loading: fetch.is_loading(),
            error: fetch.error(),
            content,
        }
    }
}
