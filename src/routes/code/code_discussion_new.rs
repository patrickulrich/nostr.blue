//! New Discussion Page
//!
//! Create a new discussion for a repository.
//! Follows patterns from code_issue_new.rs.
use crate::components::code::page_header::{CodeIcon, CodePageHeader, PublishButton};
use crate::routes::Route;
use crate::services::git_hosting::discussions::publish_discussion_by_naddr;
use crate::stores::auth_store;
use dioxus::prelude::*;
use crate::hooks::{calculate_multi_hash, use_code_repo, use_unsaved_changes};
use crate::components::ApiAuthRequiredState;
/// New discussion page component
#[component]
pub fn CodeDiscussionNew(naddr: String) -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let mut subject = use_signal(String::new);
    let mut content = use_signal(String::new);
    let mut category = use_signal(|| "general".to_string());
    let mut is_publishing = use_signal(|| false);
    let mut error_message = use_signal(|| None::<String>);
    let content_hash = use_memo(move || {
        let s = subject.read();
        let c = content.read();
        let cat = category.read();
        calculate_multi_hash(&[&s, &c, &cat])
    });
    let unsaved = use_unsaved_changes(content_hash);
    let repo = use_code_repo(&naddr, true);
    let nav = use_navigator();
    let repo_result = repo.loaded;
    if !auth.is_authenticated {
        return rsx! {
ApiAuthRequiredState {
                description: Some("Connect with your Nostr identity to start discussions.".to_string()),
                back_to: Some(Route::AddressViewer { address: naddr.clone() }),
                back_label: "Back to Repository".to_string(),
            }
        };
    }
    let handle_submit = {
        let naddr = naddr.clone();
        move |_| {
            if *is_publishing.peek() {
                return;
            }
            let subject_val = subject.read().clone();
            let content_val = content.read().clone();
            let category_val = category.read().clone();
            let naddr = naddr.clone();
            if content_val.trim().is_empty() {
                error_message.set(Some("Please provide discussion content".to_string()));
                return;
            }
            is_publishing.set(true);
            error_message.set(None);
            spawn(async move {
                let subj = if subject_val.is_empty() {
                    None
                } else {
                    Some(subject_val.as_str())
                };
                let cat = if category_val.is_empty() {
                    None
                } else {
                    Some(category_val.as_str())
                };
                match publish_discussion_by_naddr(&naddr, subj, &content_val, cat, &[]).await {
                    Ok(event_id) => {
                        unsaved.mark_saved(*content_hash.peek());
                        is_publishing.set(false);
                        nav.push(Route::CodeDiscussionDetail { note_id: event_id });
                    }
                    Err(e) => {
                        error_message.set(Some(e));
                        is_publishing.set(false);
                    }
                }
            });
        }
    };
    let repo_name = match &*repo_result.read() {
        Some(Ok(r)) => r.name.clone().unwrap_or_else(|| r.id.clone()),
        _ => "Repository".to_string(),
    };
    rsx! {
        div { class: "min-h-screen",
            CodePageHeader {
                back_to: Route::AddressViewer { address: naddr.clone() },
                back_label: "Back to repository".to_string(),
                title: "New Discussion".to_string(),
                icon: CodeIcon::Discussion,
                trailing: rsx! {
                    PublishButton {
                        busy: is_publishing,
                        label: "Start Discussion",
                        onclick: handle_submit,
                    }
                },
            }
            div { class: "p-4 space-y-6",
                if let Some(error) = error_message.read().as_ref() {
                    div { class: "p-4 bg-destructive/10 border border-destructive/20 rounded-lg text-destructive text-sm",
                        "{error}"
                    }
                }
                div { class: "p-4 bg-muted rounded-lg",
                    p { class: "text-sm text-muted-foreground",
                        "Starting discussion for "
                        span { class: "font-medium text-foreground", "{repo_name}" }
                    }
                }
                div {
                    label { class: "block text-sm font-medium mb-2",
                        "Subject "
                        span { class: "text-muted-foreground font-normal", "(optional)" }
                    }
                    input {
                        class: "w-full px-3 py-2 bg-muted rounded-lg text-sm focus:outline-hidden focus:ring-2 focus:ring-primary",
                        r#type: "text",
                        placeholder: "Discussion topic",
                        value: "{subject}",
                        oninput: move |e| subject.set(e.value()),
                    }
                }
                div {
                    label { class: "block text-sm font-medium mb-2", "Category" }
                    select {
                        class: "w-full px-3 py-2 bg-muted rounded-lg text-sm focus:outline-hidden focus:ring-2 focus:ring-primary",
                        value: "{category}",
                        onchange: move |e| category.set(e.value()),
                        option { value: "general", "General" }
                        option { value: "ideas", "Ideas" }
                        option { value: "q-a", "Q&A" }
                        option { value: "show-and-tell", "Show & Tell" }
                    }
                }
                div {
                    label { class: "block text-sm font-medium mb-2",
                        "Content "
                        span { class: "text-destructive", "*" }
                    }
                    textarea {
                        class: "w-full h-48 px-3 py-2 bg-muted rounded-lg text-sm focus:outline-hidden focus:ring-2 focus:ring-primary resize-y",
                        placeholder: "Share your thoughts, ideas, or questions...",
                        value: "{content}",
                        oninput: move |e| content.set(e.value()),
                    }
                    p { class: "text-xs text-muted-foreground mt-1",
                        "Markdown formatting is supported"
                    }
                }
            }
        }
    }
}
