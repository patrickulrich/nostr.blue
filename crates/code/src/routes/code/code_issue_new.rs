//! New Issue Page
//!
//! Create a new NIP-34 Git issue (Kind 1621) with Write/Preview markdown toggle,
//! `LabelPicker`, `NostrUserPicker` assignees, and `NostrPublishOptionsBar`.
use crate::components::code::{CodeMarkdownBody, LabelPicker, NostrUserPicker};
use crate::components::composer::{
    ComposerCard, ComposerField, ComposerSegmentedControl, ComposerShell, ComposerWidth,
    NostrOptionsCaps, NostrOptionsState, NostrPublishOptionsBar, SegmentedOption,
};
use crate::hooks::{calculate_multi_hash, use_code_repo, use_stale_guard, use_unsaved_changes};
use crate::services::git_hosting::{fetch_repo_issues, publish_issue_by_naddr_with_tags};
use crate::stores::{auth_store, nostr_client};
use dioxus::prelude::*;

/// New issue page component
#[component]
pub fn CodeIssueNew(naddr: String) -> Element {
    let mut title = use_signal(String::new);
    let mut content = use_signal(String::new);
    let mut selected_labels = use_signal(Vec::<String>::new);
    let mut existing_labels = use_signal(Vec::<String>::new);
    let mut assignees = use_signal(Vec::<String>::new);
    let mut editor_mode = use_signal(|| "write".to_string());
    let nostr_opts = use_signal(NostrOptionsState::default);
    let mut is_publishing = use_signal(|| false);
    let mut error_message = use_signal(|| None::<String>);

    let content_hash = use_memo(move || {
        let t = title.read();
        let c = content.read();
        let l = selected_labels.read().join("\0");
        let a = assignees.read().join("\0");
        calculate_multi_hash(&[&t, &c, &l, &a])
    });
    let unsaved = use_unsaved_changes(content_hash);
    let repo = use_code_repo(&naddr, true);
    let nav = use_navigator();
    let repo_result = repo.loaded;

    let labels_gen = use_stale_guard();
    use_effect(use_reactive(&naddr, move |n| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let user_relays_applied = *nostr_client::USER_RELAYS_APPLIED.read();
        let signed_in = auth_store::AUTH_STATE.read().is_authenticated;
        let generation = labels_gen.bump();
        existing_labels.set(vec![]);
        if !client_initialized || !signed_in || (has_signer && !user_relays_applied) {
            return;
        }
        spawn(async move {
            if let Ok(issues) = fetch_repo_issues(&n).await {
                if labels_gen.current() != generation {
                    return;
                }
                let mut labels: Vec<String> =
                    issues.iter().flat_map(|i| i.labels.clone()).collect();
                labels.sort();
                labels.dedup();
                existing_labels.set(labels);
            }
        });
    }));

    let naddr_for_submit = naddr.clone();
    let handle_submit = move |_: ()| {
        if *is_publishing.peek() {
            return;
        }
        let title_val = title.read().clone();
        let content_val = content.read().clone();
        let labels_val = selected_labels.read().clone();
        let assignees_val = assignees.read().clone();
        let opts_tags = nostr_opts.read().to_publish_options().to_nostr_tags();
        let naddr = naddr_for_submit.clone();
        if content_val.trim().is_empty() {
            error_message.set(Some("Please describe the issue".to_string()));
            return;
        }
        is_publishing.set(true);
        error_message.set(None);
        spawn(async move {
            let label_list: Vec<&str> = labels_val.iter().map(|s| s.as_str()).collect();
            let assignee_refs: Vec<&str> = assignees_val.iter().map(|s| s.as_str()).collect();
            let subject = (!title_val.trim().is_empty()).then_some(title_val.trim());
            match publish_issue_by_naddr_with_tags(
                &naddr,
                subject,
                &content_val,
                &label_list,
                &assignee_refs,
                &opts_tags,
            )
            .await
            {
                Ok(event_id) => {
                    unsaved.mark_saved(*content_hash.peek());
                    is_publishing.set(false);
                    nav.push(crate::route_paths::address(&(crate::utils::nips::nip19_urls::note_route_id(&event_id, None))));
                }
                Err(e) => {
                    error_message.set(Some(e));
                    is_publishing.set(false);
                }
            }
        });
    };

    let (repo_name, priority_pubkeys) = match &*repo_result.read() {
        Some(Ok(r)) => {
            let mut pks = vec![r.pubkey.clone()];
            pks.extend(r.maintainers.clone());
            (r.name.clone().unwrap_or_else(|| r.id.clone()), pks)
        }
        _ => ("Repository".to_string(), Vec::new()),
    };
    let can_submit = !*is_publishing.read() && !content.read().trim().is_empty();

    let preview_tags = {
        let mut tags = Vec::new();
        let t = title.read().trim().to_string();
        if !t.is_empty() {
            tags.push(vec!["subject".to_string(), t]);
        }
        for lbl in selected_labels.read().iter() {
            tags.push(vec!["t".to_string(), lbl.to_lowercase()]);
        }
        for pk in assignees.read().iter() {
            tags.push(vec!["p".to_string(), pk.clone()]);
        }
        tags
    };

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::CodeBracketIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::CodeBracketIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-slate-600 dark:text-slate-300"),
            title: "New Issue".to_string(),
            subtitle: Some(format!("NIP-34 Kind 1621 · {repo_name}")),
            width: ComposerWidth::Standard,
            back_route: Some(crate::route_paths::address(&naddr).into()),
            submit_label: "Create Issue".to_string(),
            submitting_label: "Publishing…".to_string(),
            can_submit,
            is_submitting: *is_publishing.read(),
            on_submit: handle_submit,
            error: error_message.read().clone(),
            on_dismiss_error: move |_| error_message.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            ComposerCard {
                title: Some(format!("Issue for {repo_name}")),
                description: Some("Published publicly as a NIP-34 Kind 1621 event linked to this repository.".to_string()),

                ComposerField { label: "Title (optional)".to_string(),
                    input {
                        class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                        r#type: "text",
                        placeholder: "Brief summary of the issue",
                        value: "{title}",
                        oninput: move |e| title.set(e.value()),
                    }
                }
                ComposerField {
                    label: "Description".to_string(),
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
                                placeholder: "Describe the issue in detail. What happened? What did you expect to happen?",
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
                ComposerField { label: "Labels (optional)".to_string(),
                    LabelPicker {
                        selected_labels: selected_labels.read().clone(),
                        on_change: move |labels: Vec<String>| selected_labels.set(labels),
                        existing_labels: existing_labels.read().clone(),
                    }
                }
                ComposerField {
                    label: "Assignees (optional)".to_string(),
                    helper: Some("Search Nostr profiles or paste npub / hex pubkey.".to_string()),
                    NostrUserPicker {
                        selected: assignees,
                        priority_pubkeys,
                        placeholder: "Search assignees or paste npub...".to_string(),
                        on_change: move |list: Vec<String>| assignees.set(list),
                    }
                }
            }

            NostrPublishOptionsBar {
                state: nostr_opts,
                caps: NostrOptionsCaps::CODE,
                event_kind: 1621,
                preview_tags,
                disabled: *is_publishing.read(),
            }
        }
    }
}
