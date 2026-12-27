//! The comments on an event, under it.
//!
//! When the viewer has an active Web of Trust graph (`wot_store::is_wot_active`),
//! top-level comment roots are ordered by trust tier (`OP → Self → Direct Follow →
//! 2nd-hop / NIP-85 → Outside Network`) and consecutive outside-network runs are
//! grouped behind a 1-tap disclosure pill (vouching the content author and viewer,
//! and preserving zap-exempt kinds). When WoT is inactive, all comments render
//! unaltered.

use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{ShieldIcon, SpinnerIcon};
use crate::components::wot::wot_author_tier;
use crate::components::ThreadedComment;
use crate::hooks::CommentThread;
use crate::stores::auth_store;
use crate::stores::social::wot_store::{self, TrustGroupedSegment};
use crate::utils::{build_thread_tree, ThreadNode};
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

/// Order top-level comment roots by trust tier (OP → Self → Direct Follow →
/// 2nd-hop / NIP-85 → Outside Network), preserving existing chronological order
/// within each tier.
fn sort_thread_roots_by_trust(
    mut roots: Vec<ThreadNode>,
    op_pubkey: &str,
    my_pubkey: Option<&str>,
    wot_active: bool,
) -> Vec<ThreadNode> {
    if !wot_active || roots.len() <= 1 {
        return roots;
    }
    roots.sort_compact_by_key(|node| {
        let pk = node.event.pubkey.to_hex();
        wot_author_tier(&pk, Some(op_pubkey), my_pubkey)
    });
    roots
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

    let mut show_all_expanded = use_signal(|| false);
    let mut revealed_outside = use_signal(HashSet::<String>::new);

    let _wot_ver = *wot_store::WOT_VERSION.read();
    let wot_active = wot_store::is_wot_active();
    let op_pubkey = props.root.pubkey.to_hex();
    let my_pubkey = auth_store::get_pubkey();

    let mut vouched: HashSet<String> = HashSet::new();
    vouched.insert(op_pubkey.to_ascii_lowercase());
    if let Some(ref me) = my_pubkey {
        vouched.insert(me.to_ascii_lowercase());
    }

    let raw_tree = build_thread_tree(comments, &props.root.id);
    let ordered_tree =
        sort_thread_roots_by_trust(raw_tree, &op_pubkey, my_pubkey.as_deref(), wot_active);

    let outside_root_count = if wot_active {
        ordered_tree
            .iter()
            .filter(|node| {
                let pk = node.event.pubkey.to_hex().to_ascii_lowercase();
                !vouched.contains(&pk)
                    && !wot_store::is_zap_exempt_kind(node.event.kind)
                    && !wot_store::is_known_or_trusted(&pk)
            })
            .count()
    } else {
        0
    };

    let collapse_enabled = wot_active && !*show_all_expanded.read();
    let revealed_snapshot = revealed_outside.read().clone();
    let segments = wot_store::group_outside_network_runs(
        ordered_tree,
        collapse_enabled,
        &revealed_snapshot,
        &vouched,
        |node| node.event.id.to_hex(),
        |node| node.event.pubkey.to_hex(),
        |node| node.event.kind,
        |pk| !wot_store::is_known_or_trusted(pk),
    );
    let has_comments = !segments.is_empty();

    rsx! {
        div { class: "pt-6 px-4",
            div { class: "mb-6 flex items-center justify-between flex-wrap gap-3",
                div { class: "flex items-center gap-2.5 flex-wrap",
                    h3 { class: "text-2xl font-bold", "{heading}" }
                    if wot_active && outside_root_count > 0 {
                        div {
                            class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60 text-xs",
                            role: "group",
                            aria_label: "Comment trust filter",
                            button {
                                r#type: "button",
                                aria_pressed: "{!*show_all_expanded.read()}",
                                class: if !*show_all_expanded.read() {
                                    "inline-flex items-center gap-1 px-2.5 py-1 rounded-full font-semibold bg-background text-emerald-700 dark:text-emerald-300 shadow-2xs transition cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1 px-2.5 py-1 rounded-full font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| show_all_expanded.set(false),
                                ShieldIcon { class: "w-3 h-3".to_string() }
                                span { "Network first" }
                            }
                            button {
                                r#type: "button",
                                aria_pressed: "{*show_all_expanded.read()}",
                                class: if *show_all_expanded.read() {
                                    "px-2.5 py-1 rounded-full font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer"
                                } else {
                                    "px-2.5 py-1 rounded-full font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                                },
                                onclick: move |_| show_all_expanded.set(true),
                                "All"
                            }
                        }
                    }
                }
                {props.trailing}
            }
            if *thread.loading.read() {
                div { class: "flex items-center justify-center py-10",
                    div { class: "flex items-center gap-2 text-muted-foreground text-sm",
                        SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                        span { "Loading comments..." }
                    }
                }
            } else if let Some(err) = error.as_ref() {
                div { class: "flex flex-col items-center justify-center py-10 px-4 text-center",
                    p { class: "text-destructive font-medium", "Could not load comments" }
                    p { class: "text-sm text-muted-foreground mt-1 mb-4", "{err}" }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition cursor-pointer",
                        onclick: move |_| thread.refresh.call(()),
                        "Retry"
                    }
                }
            } else if partial && !has_comments {
                div { class: "flex flex-col items-center justify-center py-10 px-4 text-center text-muted-foreground",
                    p { "Comments unavailable" }
                    p { class: "text-sm", "Showing 0 of {known_total} known comments." }
                }
            } else if !has_comments {
                div { class: "flex flex-col items-center justify-center py-10 px-4 text-center text-muted-foreground",
                    p { "No comments yet" }
                    p { class: "text-sm", "Be the first to comment!" }
                }
            } else {
                div { class: "divide-y divide-border",
                    for (seg_idx, segment) in segments.into_iter().enumerate() {
                        match segment {
                            TrustGroupedSegment::Visible(node) => rsx! {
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
                            },
                            TrustGroupedSegment::CollapsedOutside(hidden_nodes) => {
                                let hidden_count = hidden_nodes.len();
                                let ids_to_reveal: Vec<String> = hidden_nodes
                                    .iter()
                                    .map(|n| n.event.id.to_hex())
                                    .collect();
                                let noun = if hidden_count == 1 { "comment" } else { "comments" };
                                rsx! {
                                    div {
                                        key: "wot-collapsed-{seg_idx}-{hidden_count}",
                                        class: "py-3 flex justify-center",
                                        button {
                                            r#type: "button",
                                            class: "inline-flex items-center gap-2 px-3.5 py-1.5 rounded-full bg-muted/60 hover:bg-accent border border-border/70 text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                                            onclick: move |_| {
                                                let mut set = revealed_outside.write();
                                                for id in &ids_to_reveal {
                                                    set.insert(id.clone());
                                                }
                                            },
                                            ShieldIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                            span { "Show {hidden_count} {noun} from outside your network" }
                                        }
                                    }
                                }
                            }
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
    use nostr::event::{EventBuilder, FinalizeEvent, Kind};
    use nostr::key::Keys;

    /// The heading counts the comments when they are all there, and
    /// says how many are missing when they are not.
    #[test]
    fn the_heading_counts_what_is_loaded_and_what_is_known() {
        assert_eq!(comment_heading(0, 0), "Comments");
        assert_eq!(comment_heading(3, 3), "Comments (3)");
        assert_eq!(comment_heading(0, 4), "Comments (showing 0 of 4)");
        assert_eq!(comment_heading(2, 5), "Comments (showing 2 of 5)");
    }

    #[test]
    fn op_and_self_comments_are_sorted_first_and_vouched_from_collapse() {
        let op_keys = Keys::generate();
        let me_keys = Keys::generate();
        let stranger_keys = Keys::generate();

        let stranger_ev = EventBuilder::new(Kind::TextNote, "stranger")
            .finalize(&stranger_keys)
            .unwrap();
        let me_ev = EventBuilder::new(Kind::TextNote, "me")
            .finalize(&me_keys)
            .unwrap();
        let op_ev = EventBuilder::new(Kind::TextNote, "op")
            .finalize(&op_keys)
            .unwrap();
        let zap_ev = EventBuilder::new(Kind::ZapReceipt, "")
            .finalize(&stranger_keys)
            .unwrap();

        let nodes = vec![
            ThreadNode {
                event: stranger_ev.clone(),
                children: Vec::new(),
            },
            ThreadNode {
                event: me_ev.clone(),
                children: Vec::new(),
            },
            ThreadNode {
                event: op_ev.clone(),
                children: Vec::new(),
            },
            ThreadNode {
                event: zap_ev.clone(),
                children: Vec::new(),
            },
        ];

        let op_hex = op_keys.public_key().to_hex();
        let me_hex = me_keys.public_key().to_hex();
        let sorted = sort_thread_roots_by_trust(nodes, &op_hex, Some(&me_hex), true);
        assert_eq!(sorted[0].event.id, op_ev.id);
        assert_eq!(sorted[1].event.id, me_ev.id);

        let mut vouched = HashSet::new();
        vouched.insert(op_hex);
        vouched.insert(me_hex);
        let segments = wot_store::group_outside_network_runs(
            sorted,
            true,
            &HashSet::new(),
            &vouched,
            |n| n.event.id.to_hex(),
            |n| n.event.pubkey.to_hex(),
            |n| n.event.kind,
            |_| true,
        );
        // OP visible, Self visible, Stranger collapsed, Zap receipt visible (exempt)
        assert_eq!(segments.len(), 4);
        assert!(matches!(segments[0], TrustGroupedSegment::Visible(_)));
        assert!(matches!(segments[1], TrustGroupedSegment::Visible(_)));
        assert!(matches!(
            segments[2],
            TrustGroupedSegment::CollapsedOutside(ref v) if v.len() == 1 && v[0].event.id == stranger_ev.id
        ));
        assert!(matches!(
            segments[3],
            TrustGroupedSegment::Visible(ref n) if n.event.id == zap_ev.id
        ));
    }
}
