//! New Discussion Page
//!
//! Create a new NIP-23 (Kind 30023) discussion for a repository with Write/Preview
//! markdown rendering and `NostrPublishOptionsBar`.
use crate::components::code::CodeMarkdownBody;
use crate::components::composer::{
    ComposerCard, ComposerField, ComposerSegmentedControl, ComposerShell, ComposerWidth,
    NostrOptionsCaps, NostrOptionsState, NostrPublishOptionsBar, SegmentedOption,
};
use crate::hooks::{calculate_multi_hash, use_code_repo, use_unsaved_changes};
use crate::services::git_hosting::discussions::publish_discussion_by_naddr_with_tags;
use dioxus::prelude::*;

/// New discussion page component
#[component]
pub fn CodeDiscussionNew(naddr: String) -> Element {
    let mut subject = use_signal(String::new);
    let mut content = use_signal(String::new);
    let mut category = use_signal(|| "general".to_string());
    let mut editor_mode = use_signal(|| "write".to_string());
    let nostr_opts = use_signal(NostrOptionsState::default);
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

    let naddr_for_submit = naddr.clone();
    let handle_submit = use_callback(move |_: ()| {
        if *is_publishing.peek() {
            return;
        }
        let subject_val = subject.read().clone();
        let content_val = content.read().clone();
        let category_val = category.read().clone();
        let opts_tags = nostr_opts.read().to_publish_options().to_nostr_tags();
        let naddr = naddr_for_submit.clone();
        if content_val.trim().is_empty() {
            error_message.set(Some("Please provide discussion content".to_string()));
            return;
        }
        is_publishing.set(true);
        error_message.set(None);
        spawn(async move {
            let subj = (!subject_val.trim().is_empty()).then_some(subject_val.trim());
            let cat = (!category_val.trim().is_empty()).then_some(category_val.trim());
            match publish_discussion_by_naddr_with_tags(
                &naddr,
                subj,
                &content_val,
                cat,
                &[],
                &opts_tags,
            )
            .await
            {
                Ok(event_id) => {
                    unsaved.mark_saved(*content_hash.peek());
                    is_publishing.set(false);
                    nav.push(crate::route_paths::address(&(crate::utils::nips::nip19_urls::note_route_id_with_kind(
                            &event_id,
                            None,
                            Some(nostr_sdk::prelude::Kind::LongFormTextNote),
                        ))));
                }
                Err(e) => {
                    error_message.set(Some(e));
                    is_publishing.set(false);
                }
            }
        });
    });

    let repo_name = match &*repo_result.read() {
        Some(Ok(r)) => r.name.clone().unwrap_or_else(|| r.id.clone()),
        _ => "Repository".to_string(),
    };
    let can_submit = !*is_publishing.read() && !content.read().trim().is_empty();

    let preview_tags = {
        let mut tags = Vec::new();
        let s = subject.read().trim().to_string();
        if !s.is_empty() {
            tags.push(vec!["title".to_string(), s]);
        }
        tags.push(vec!["category".to_string(), category.read().clone()]);
        tags
    };

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::CodeBracketIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::CodeBracketIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-slate-600 dark:text-slate-300"),
            title: "New Discussion".to_string(),
            subtitle: Some(format!("NIP-23 Kind 30023 · {repo_name}")),
            width: ComposerWidth::Compact,
            back_route: Some(crate::route_paths::address(&naddr).into()),
            submit_label: "Start Discussion".to_string(),
            submitting_label: "Publishing…".to_string(),
            can_submit,
            is_submitting: *is_publishing.read(),
            on_submit: handle_submit,
            error: error_message.read().clone(),
            on_dismiss_error: move |_| error_message.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            ComposerCard {
                title: Some(format!("Discussion in {repo_name}")),
                ComposerField { label: "Subject (optional)".to_string(),
                    input {
                        class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                        r#type: "text",
                        placeholder: "Discussion topic",
                        value: "{subject}",
                        oninput: move |e| subject.set(e.value()),
                    }
                }
                ComposerField { label: "Category".to_string(),
                    select {
                        class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                        value: "{category}",
                        onchange: move |e| category.set(e.value()),
                        option { value: "general", "General" }
                        option { value: "ideas", "Ideas" }
                        option { value: "q-a", "Q&A" }
                        option { value: "show-and-tell", "Show & Tell" }
                    }
                }
                ComposerField {
                    label: "Content".to_string(),
                    required: true,
                    helper: Some("Markdown formatting with fenced code blocks is supported.".to_string()),
                    div { class: "space-y-2.5",
                        ComposerSegmentedControl {
                            options: vec![
                                SegmentedOption::new("write", "Write"),
                                SegmentedOption::new("preview", "Preview"),
                            ],
                            value: editor_mode.read().clone(),
                            on_change: move |v| editor_mode.set(v),
                        }
                        if *editor_mode.read() == "write" {
                            textarea {
                                class: "w-full h-48 px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50 resize-y",
                                placeholder: "Share your thoughts, ideas, or questions...",
                                value: "{content}",
                                oninput: move |e| content.set(e.value()),
                            }
                        } else {
                            div { class: "min-h-48 p-4 bg-background border border-border rounded-xl",
                                if content.read().trim().is_empty() {
                                    p { class: "text-sm text-muted-foreground italic", "Nothing to preview yet." }
                                } else {
                                    CodeMarkdownBody { content: content.read().clone() }
                                }
                            }
                        }
                    }
                }
            }

            NostrPublishOptionsBar {
                state: nostr_opts,
                caps: NostrOptionsCaps::CODE,
                event_kind: 30023,
                preview_tags,
                disabled: *is_publishing.read(),
            }
        }
    }
}
