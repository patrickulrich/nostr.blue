//! Discussion comments and Photos & Notes recap tabs for
//! [`super::CalendarEventViewer`].

use crate::components::{AuthorHeader, NoteCard};
use crate::stores::calendar_store::CalendarEventComment;
use crate::stores::profiles;
use crate::utils::time::format_relative_time;
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use nostr::types::time::Timestamp;
use nostr_sdk::prelude::Event as NostrEvent;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BottomTab {
    Discussion,
    PhotosAndNotes,
}

#[component]
pub(super) fn EventDiscussionTabs(
    mut bottom_tab: Signal<BottomTab>,
    has_signer: bool,
    comments: ReadSignal<Vec<CalendarEventComment>>,
    comments_loading: ReadSignal<bool>,
    mut comment_input: Signal<String>,
    comment_posting: ReadSignal<bool>,
    comment_error: ReadSignal<Option<String>>,
    on_submit_comment: EventHandler<()>,
    recap_loaded: ReadSignal<bool>,
    recap_notes: ReadSignal<Vec<NostrEvent>>,
) -> Element {
    rsx! {
        div { class: "rounded-xl border border-border bg-card p-4 space-y-4",
            div { class: "flex items-center gap-2 border-b border-border pb-2",
                button {
                    r#type: "button",
                    class: if *bottom_tab.read() == BottomTab::Discussion {
                        "px-3 py-1.5 rounded-lg text-xs font-semibold bg-primary text-primary-foreground"
                    } else {
                        "px-3 py-1.5 rounded-lg text-xs font-medium text-muted-foreground hover:bg-accent"
                    },
                    onclick: move |_| bottom_tab.set(BottomTab::Discussion),
                    "Discussion ({comments.read().len()})"
                }
                button {
                    r#type: "button",
                    class: if *bottom_tab.read() == BottomTab::PhotosAndNotes {
                        "px-3 py-1.5 rounded-lg text-xs font-semibold bg-primary text-primary-foreground"
                    } else {
                        "px-3 py-1.5 rounded-lg text-xs font-medium text-muted-foreground hover:bg-accent"
                    },
                    onclick: move |_| bottom_tab.set(BottomTab::PhotosAndNotes),
                    "Photos & Notes"
                }
            }

            if *bottom_tab.read() == BottomTab::Discussion {
                if has_signer {
                    div { class: "flex gap-2",
                        textarea {
                            class: "flex-1 px-3 py-2 bg-muted rounded-lg border border-border focus:border-primary focus:outline-hidden text-sm resize-none",
                            placeholder: "Ask a question or post a comment…",
                            rows: "2",
                            value: "{comment_input}",
                            oninput: move |e| comment_input.set(e.value()),
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg text-xs font-medium hover:opacity-90 disabled:opacity-50 self-end",
                            disabled: *comment_posting.read() || comment_input.read().trim().is_empty(),
                            onclick: move |_| on_submit_comment.call(()),
                            if *comment_posting.read() { "…" } else { "Post" }
                        }
                    }
                }
                if let Some(ref cerr) = *comment_error.read() {
                    p { class: "text-xs text-destructive", "{cerr}" }
                }
                if *comments_loading.read() {
                    div { class: "h-16 rounded-lg bg-muted animate-pulse" }
                } else if comments.read().is_empty() {
                    p { class: "text-xs text-muted-foreground text-center py-4",
                        "No comments yet. Start the conversation!"
                    }
                } else {
                    div { class: "space-y-3",
                        for c in comments.read().iter() {
                            {
                                let cm = profiles::get_profile_tracked(&c.pubkey);
                                let cname = cm
                                    .as_ref()
                                    .and_then(profiles::display_name_or_name)
                                    .unwrap_or_else(|| truncate_pubkey(&c.pubkey));
                                let cpic = cm.and_then(|m| m.picture);
                                let rel = format_relative_time(Timestamp::from(c.created_at));
                                rsx! {
                                    div {
                                        key: "cm-{c.event_id}",
                                        class: if c.is_organizer_update {
                                            "p-3 rounded-xl border border-primary/40 bg-primary/5 space-y-1.5"
                                        } else {
                                            "p-3 rounded-xl bg-muted/50 space-y-1.5"
                                        },
                                        div { class: "flex items-center justify-between gap-2",
                                            AuthorHeader {
                                                pubkey: c.pubkey.clone(),
                                                name: cname,
                                                picture: cpic,
                                                avatar_class: "w-6 h-6 rounded-full".to_string(),
                                                disc_class: "bg-primary/20 text-primary text-[10px] font-bold".to_string(),
                                                name_class: "text-xs font-semibold hover:underline".to_string(),
                                            }
                                            div { class: "flex items-center gap-1.5",
                                                if c.is_organizer_update {
                                                    span { class: "px-2 py-0.5 rounded-full bg-primary text-primary-foreground text-[10px] font-bold uppercase",
                                                        "Organizer Update"
                                                    }
                                                }
                                                span { class: "text-[11px] text-muted-foreground", "{rel}" }
                                            }
                                        }
                                        p { class: "text-sm text-foreground whitespace-pre-wrap", "{c.content}" }
                                    }
                                }
                            }
                        }
                    }
                }
            } else if !*recap_loaded.read() {
                div { class: "h-24 rounded-lg bg-muted animate-pulse" }
            } else if recap_notes.read().is_empty() {
                p { class: "text-xs text-muted-foreground text-center py-6",
                    "No photos or notes referencing this event yet."
                }
            } else {
                div { class: "divide-y divide-border",
                    for note in recap_notes.read().iter() {
                        NoteCard {
                            key: "recap-{note.id}",
                            event: note.clone(),
                            collapsible: true,
                        }
                    }
                }
            }
        }
    }
}
