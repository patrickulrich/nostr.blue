//! The comments on an event, under it.

use crate::components::ThreadedComment;
use crate::hooks::CommentThread;
use crate::utils::build_thread_tree;
use dioxus::prelude::*;
use nostr_sdk::prelude::Event as NostrEvent;
use std::collections::HashSet;
use std::rc::Rc;

/// What the comments are called: how many there are, and how many of
/// them the page could not load.
fn comment_heading(loaded: usize, known_total: usize) -> String {
    if known_total > loaded {
        format!("Comments (showing {loaded} of {known_total})")
    } else if known_total > 0 {
        format!("Comments ({known_total})")
    } else {
        "Comments".to_string()
    }
}

/// The comments on an event, under it: the heading with how many there
/// are, the spinner while they load, the error with a way to retry, the
/// empty states, and the thread itself.
#[derive(Props, Clone, PartialEq)]
pub struct CommentThreadSectionProps {
    pub thread: CommentThread,
    /// The event the comments are on.
    pub root: NostrEvent,
    /// The root a reply made from the thread names. The event itself,
    /// or `None` where a reply is left to name its own.
    #[props(default)]
    pub reply_root: Option<NostrEvent>,
    #[props(default = None)]
    pub cached_muted_posts: Option<Rc<HashSet<String>>>,
    #[props(default = None)]
    pub cached_blocked_users: Option<Rc<HashSet<String>>>,
    #[props(default = None)]
    pub cached_muted_words: Option<Rc<HashSet<String>>>,
    /// What stands at the right of the heading: the way to reply.
    #[props(default)]
    pub trailing: Option<Element>,
}

#[component]
pub fn CommentThreadSection(props: CommentThreadSectionProps) -> Element {
    let thread = props.thread;
    let heading = comment_heading(thread.loaded(), thread.known_total());
    let partial = thread.partial();
    let known_total = thread.known_total();
    let error = thread.error.read().clone();
    let comments = thread.comments.read().clone();
    let thread_tree = build_thread_tree(comments, &props.root.id);
    rsx! {
        div { class: "pt-6 px-4",
            div { class: "mb-6 flex items-center justify-between",
                h3 { class: "text-2xl font-bold", "{heading}" }
                {props.trailing}
            }
            if *thread.loading.read() {
                div { class: "flex items-center justify-center py-10",
                    div { class: "text-center",
                        div { class: "animate-spin text-4xl mb-2", "\u{26A1}" }
                        p { class: "text-muted-foreground", "Loading comments..." }
                    }
                }
            } else if let Some(err) = error.as_ref() {
                div { class: "flex flex-col items-center justify-center py-10 px-4 text-center",
                    p { class: "text-destructive font-medium", "Could not load comments" }
                    p { class: "text-sm text-muted-foreground mt-1 mb-4", "{err}" }
                    button {
                        class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition",
                        onclick: move |_| thread.refresh.call(()),
                        "Retry"
                    }
                }
            } else if partial && thread_tree.is_empty() {
                div { class: "flex flex-col items-center justify-center py-10 px-4 text-center text-muted-foreground",
                    p { "Comments unavailable" }
                    p { class: "text-sm", "Showing 0 of {known_total} known comments." }
                }
            } else if thread_tree.is_empty() {
                div { class: "flex flex-col items-center justify-center py-10 px-4 text-center text-muted-foreground",
                    p { "No comments yet" }
                    p { class: "text-sm", "Be the first to comment!" }
                }
            } else {
                div { class: "divide-y divide-border",
                    for node in thread_tree {
                        ThreadedComment {
                            key: "{node.event.id}",
                            node: node.clone(),
                            depth: 0,
                            root_event: props.reply_root.clone(),
                            cached_muted_posts: props.cached_muted_posts.clone(),
                            cached_blocked_users: props.cached_blocked_users.clone(),
                            cached_muted_words: props.cached_muted_words.clone(),
                            on_reply: Some(EventHandler::new(move |reply_event: NostrEvent| {
                                thread.add.call(reply_event)
                            })),
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The heading counts the comments when they are all there, and
    /// says how many are missing when they are not.
    #[test]
    fn the_heading_counts_what_is_loaded_and_what_is_known() {
        assert_eq!(comment_heading(0, 0), "Comments");
        assert_eq!(comment_heading(3, 3), "Comments (3)");
        assert_eq!(comment_heading(0, 4), "Comments (showing 0 of 4)");
        assert_eq!(comment_heading(2, 5), "Comments (showing 2 of 5)");
    }
}
