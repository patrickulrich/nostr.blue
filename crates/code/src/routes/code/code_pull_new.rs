//! New Pull Request Page
//!
//! Create a NIP-34 Git Patch (Kind 1617 Cover Letter or Single Patch) OR
//! a Branch-Based Pull Request (Kind 1618) with Write/Preview and `NostrPublishOptionsBar`.
use crate::components::code::{CodeMarkdownBody, DiffViewer};
use crate::components::composer::{
    ComposerCard, ComposerField, ComposerSegmentedControl, ComposerShell, ComposerTagChips,
    ComposerWidth, NostrOptionsCaps, NostrOptionsState, NostrPublishOptionsBar, SegmentedOption,
};
use crate::hooks::{calculate_multi_hash, use_code_repo, use_unsaved_changes};
use crate::services::git_hosting::{
    publish_patch_by_naddr_with_tags, publish_pull_request_by_naddr_with_tags,
};
use crate::utils::nip34::decode_event_id;
use dioxus::prelude::*;

/// Validate a git branch name per git-check-ref-format rules.
fn is_valid_git_refname(name: &str) -> bool {
    if name.is_empty() || name == "@" || name == "HEAD" {
        return false;
    }
    if name.starts_with('-') || name.starts_with('.') || name.starts_with('/') {
        return false;
    }
    if name.ends_with(".lock") || name.ends_with('/') || name.ends_with('.') {
        return false;
    }
    if name.contains("@{")
        || name.contains("//")
        || name.contains("..")
        || name.contains('~')
        || name.contains('^')
        || name.contains(':')
        || name.contains('?')
        || name.contains('*')
        || name.contains('\\')
        || name.contains('[')
        || name.contains(' ')
    {
        return false;
    }
    if name.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f) {
        return false;
    }
    for component in name.split('/') {
        if component.is_empty() || component.starts_with('.') || component.ends_with(".lock") {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::is_valid_git_refname;

    #[test]
    fn is_valid_git_refname_accepts_valid_names() {
        for case in [
            "feature/foo",
            "main",
            "v1.0.0",
            "bugfix/login-flow",
            "release/2026.03",
            "topic_123",
        ] {
            assert!(is_valid_git_refname(case), "expected '{case}' to be accepted");
        }
    }

    #[test]
    fn is_valid_git_refname_rejects_invalid_names() {
        for case in [
            "",
            "@",
            "HEAD",
            "has space",
            "foo..bar",
            "foo~bar",
            "foo^bar",
            "foo:bar",
            "bad\u{0001}char",
            "bad\u{007f}char",
            "branch.lock",
            "-branch",
            ".hidden",
            "/start",
            "trailing/",
            "trailing.",
            "refs@{1}",
            "double//slash",
            "wild?card",
            "glob*name",
            r"back\slash",
            "bracket[name",
            "foo/.hidden",
            "foo/bar.lock",
            "topic.lock/x",
        ] {
            assert!(!is_valid_git_refname(case), "expected '{case}' to be rejected");
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PrMode {
    BranchPr,
    CoverLetter,
    SinglePatch,
}

impl PrMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::BranchPr => "branch",
            Self::CoverLetter => "cover",
            Self::SinglePatch => "patch",
        }
    }
    fn from_str(s: &str) -> Self {
        match s {
            "cover" => Self::CoverLetter,
            "patch" => Self::SinglePatch,
            _ => Self::BranchPr,
        }
    }
}

#[component]
pub fn CodePullNew(naddr: String) -> Element {
    let mut pr_mode = use_signal(|| PrMode::BranchPr);
    let mut subject = use_signal(String::new);
    let mut content = use_signal(String::new);
    let mut commit = use_signal(String::new);
    let mut parent_commit = use_signal(String::new);
    let mut clone_urls_input = use_signal(String::new);
    let labels = use_signal(Vec::<String>::new);
    let mut closes_issues = use_signal(String::new);
    let mut branch_name = use_signal(String::new);
    let mut editor_mode = use_signal(|| "write".to_string());
    let nostr_opts = use_signal(NostrOptionsState::default);
    let mut is_publishing = use_signal(|| false);
    let mut error_message = use_signal(|| None::<String>);

    let content_hash = use_memo(move || {
        let s = subject.read();
        let c = content.read();
        let cm = commit.read();
        let pm = parent_commit.read();
        let cu = clone_urls_input.read();
        let lb = labels.read().join(",");
        let cl = closes_issues.read();
        let br = branch_name.read();
        calculate_multi_hash(&[&s, &c, &cm, &pm, &cu, &lb, &cl, &br])
    });
    let unsaved = use_unsaved_changes(content_hash);
    let repo = use_code_repo(&naddr, false);
    let nav = use_navigator();
    let repo_result = repo.loaded;

    // Prefill clone URL from repository when loaded (if user hasn't typed one yet)
    use_effect(move || {
        let clone_urls = match &*repo_result.read() {
            Some(Ok(r)) if !r.clone.is_empty() => Some(r.clone.join("\n")),
            _ => None,
        };
        if let Some(urls) = clone_urls {
            let input_empty = clone_urls_input.peek().trim().is_empty();
            if input_empty {
                clone_urls_input.set(urls);
            }
        }
    });

    let naddr_for_submit = naddr.clone();
    let handle_submit = use_callback(move |_: ()| {
        if *is_publishing.peek() {
            return;
        }
        let mode = *pr_mode.read();
        let subject_val = subject.read().trim().to_string();
        let content_val = content.read().clone();
        let commit_val = commit.read().trim().to_string();
        let parent_val = parent_commit.read().trim().to_string();
        let clone_val = clone_urls_input.read().clone();
        let labels_val = labels.read().clone();
        let closes_val = closes_issues.read().clone();
        let branch_val = branch_name.read().trim().to_string();
        let opts_tags = nostr_opts.read().to_publish_options().to_nostr_tags();
        let naddr = naddr_for_submit.clone();

        if content_val.trim().is_empty() {
            error_message.set(Some(match mode {
                PrMode::BranchPr => "Please describe your pull request".to_string(),
                PrMode::CoverLetter => "Please enter a cover letter".to_string(),
                PrMode::SinglePatch => "Please enter patch content".to_string(),
            }));
            return;
        }
        if !branch_val.is_empty() && !is_valid_git_refname(&branch_val) {
            error_message.set(Some(format!(
                "Invalid branch name '{branch_val}': contains invalid git ref characters"
            )));
            return;
        }

        // Accept note1, nevent1, or 64-char hex event IDs in Closes Issues
        let mut closes_hex_list = Vec::new();
        for raw in closes_val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            match decode_event_id(raw) {
                Ok(eid) => closes_hex_list.push(eid.to_hex()),
                Err(_) => {
                    error_message.set(Some(format!(
                        "Invalid issue reference '{raw}': enter note1..., nevent1..., or 64-char hex ID"
                    )));
                    return;
                }
            }
        }

        is_publishing.set(true);
        error_message.set(None);

        spawn(async move {
            let label_list: Vec<&str> = labels_val.iter().map(|s| s.as_str()).collect();
            let closes_refs: Vec<&str> = closes_hex_list.iter().map(|s| s.as_str()).collect();
            let branch_ref = (!branch_val.is_empty()).then_some(branch_val.as_str());

            let result = match mode {
                PrMode::BranchPr => {
                    if commit_val.is_empty() {
                        error_message.set(Some(
                            "Commit tip SHA is required for a Branch PR (Kind 1618)".to_string(),
                        ));
                        is_publishing.set(false);
                        return;
                    }
                    let clone_lines: Vec<String> = clone_val
                        .lines()
                        .flat_map(|l| l.split(','))
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if clone_lines.is_empty() {
                        error_message.set(Some(
                            "At least one clone URL is required for a Branch PR (Kind 1618)"
                                .to_string(),
                        ));
                        is_publishing.set(false);
                        return;
                    }
                    let clone_refs: Vec<&str> = clone_lines.iter().map(|s| s.as_str()).collect();
                    let merge_base_ref = (!parent_val.is_empty()).then_some(parent_val.as_str());
                    let subj = if subject_val.is_empty() {
                        content_val.lines().next().unwrap_or("Pull Request").trim()
                    } else {
                        subject_val.as_str()
                    };
                    publish_pull_request_by_naddr_with_tags(
                        &naddr,
                        subj,
                        &content_val,
                        &commit_val,
                        &clone_refs,
                        branch_ref,
                        merge_base_ref,
                        &label_list,
                        &closes_refs,
                        &opts_tags,
                    )
                    .await
                }
                PrMode::CoverLetter | PrMode::SinglePatch => {
                    let is_cover = mode == PrMode::CoverLetter;
                    let (commit_ref, parent_ref) = if is_cover {
                        (None, None)
                    } else {
                        let cr = if commit_val.is_empty() {
                            None
                        } else if (commit_val.len() != 40 && commit_val.len() != 64)
                            || !commit_val.chars().all(|c| c.is_ascii_hexdigit())
                        {
                            error_message.set(Some(format!(
                                "Invalid commit hash '{commit_val}': must be 40 (SHA-1) or 64 (SHA-256) hex chars"
                            )));
                            is_publishing.set(false);
                            return;
                        } else {
                            Some(commit_val.as_str())
                        };
                        let pr = if parent_val.is_empty() {
                            None
                        } else if (parent_val.len() != 40 && parent_val.len() != 64)
                            || !parent_val.chars().all(|c| c.is_ascii_hexdigit())
                        {
                            error_message.set(Some(format!(
                                "Invalid parent commit hash '{parent_val}': must be 40 or 64 hex chars"
                            )));
                            is_publishing.set(false);
                            return;
                        } else {
                            Some(parent_val.as_str())
                        };
                        (cr, pr)
                    };
                    publish_patch_by_naddr_with_tags(
                        &naddr,
                        &content_val,
                        commit_ref,
                        parent_ref,
                        is_cover,
                        &label_list,
                        &closes_refs,
                        branch_ref,
                        &opts_tags,
                    )
                    .await
                }
            };

            match result {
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
    });

    let repo_name = match &*repo_result.read() {
        Some(Ok(r)) => r.name.clone().unwrap_or_else(|| r.id.clone()),
        _ => "Repository".to_string(),
    };
    let mode = *pr_mode.read();
    let can_submit = !*is_publishing.read()
        && !content.read().trim().is_empty()
        && (mode != PrMode::BranchPr
            || (!commit.read().trim().is_empty() && !clone_urls_input.read().trim().is_empty()));
    let event_kind: u16 = if mode == PrMode::BranchPr { 1618 } else { 1617 };

    let preview_tags = {
        let mut tags = Vec::new();
        if mode == PrMode::BranchPr {
            if !subject.read().trim().is_empty() {
                tags.push(vec!["subject".to_string(), subject.read().trim().to_string()]);
            }
            if !commit.read().trim().is_empty() {
                tags.push(vec!["c".to_string(), commit.read().trim().to_string()]);
            }
        }
        if !branch_name.read().trim().is_empty() {
            tags.push(vec![
                "branch-name".to_string(),
                branch_name.read().trim().to_string(),
            ]);
        }
        for l in labels.read().iter() {
            tags.push(vec!["t".to_string(), l.to_lowercase()]);
        }
        tags
    };

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::CodeBracketIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::CodeBracketIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-slate-600 dark:text-slate-300"),
            title: "New Pull Request".to_string(),
            subtitle: Some(format!("NIP-34 Kind {event_kind} · {repo_name}")),
            width: ComposerWidth::Standard,
            back_route: Some(crate::route_paths::address(&naddr).into()),
            submit_label: if mode == PrMode::BranchPr {
                "Open Pull Request".to_string()
            } else {
                "Submit Patch".to_string()
            },
            submitting_label: "Publishing…".to_string(),
            can_submit,
            is_submitting: *is_publishing.read(),
            on_submit: handle_submit,
            error: error_message.read().clone(),
            on_dismiss_error: move |_| error_message.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            ComposerCard {
                title: Some(format!("Contribute to {repo_name}")),
                description: Some("Open a NIP-34 Branch PR (Kind 1618) pointing to your git clone & commit tip, or submit an inline Kind 1617 patch.".to_string()),

                ComposerField { label: "Submission Format".to_string(),
                    ComposerSegmentedControl {
                        options: vec![
                            SegmentedOption::new("branch", "Branch PR (1618)"),
                            SegmentedOption::new("cover", "Cover Letter (1617)"),
                            SegmentedOption::new("patch", "Single Patch (1617)"),
                        ],
                        value: mode.as_str().to_string(),
                        on_change: move |v: String| pr_mode.set(PrMode::from_str(&v)),
                    }
                }

                if mode == PrMode::BranchPr {
                    ComposerField { label: "Title / Subject".to_string(),
                        input {
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                            r#type: "text",
                            placeholder: "Short summary of your pull request",
                            value: "{subject}",
                            oninput: move |e| subject.set(e.value()),
                        }
                    }
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                        ComposerField {
                            label: "Commit Tip SHA".to_string(),
                            required: true,
                            input {
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                r#type: "text",
                                placeholder: "40-char SHA-1 commit hash",
                                value: "{commit}",
                                oninput: move |e| commit.set(e.value()),
                            }
                        }
                        ComposerField { label: "Merge-Base SHA (optional)".to_string(),
                            input {
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                r#type: "text",
                                placeholder: "40-char base commit hash",
                                value: "{parent_commit}",
                                oninput: move |e| parent_commit.set(e.value()),
                            }
                        }
                    }
                    ComposerField {
                        label: "Clone URL(s)".to_string(),
                        required: true,
                        helper: Some("One or more HTTPS git URLs where the PR branch can be fetched.".to_string()),
                        textarea {
                            class: "w-full h-20 px-3.5 py-2.5 bg-background border border-border rounded-xl text-xs font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/50 resize-y",
                            placeholder: "https://git.example.com/user/repo.git",
                            value: "{clone_urls_input}",
                            oninput: move |e| clone_urls_input.set(e.value()),
                        }
                    }
                } else if mode == PrMode::SinglePatch {
                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-4",
                        ComposerField { label: "Commit Hash (optional)".to_string(),
                            input {
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                r#type: "text",
                                placeholder: "40 or 64 char hex SHA",
                                value: "{commit}",
                                oninput: move |e| commit.set(e.value()),
                            }
                        }
                        ComposerField { label: "Parent Commit (optional)".to_string(),
                            input {
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                r#type: "text",
                                placeholder: "40 or 64 char hex SHA",
                                value: "{parent_commit}",
                                oninput: move |e| parent_commit.set(e.value()),
                            }
                        }
                    }
                }

                ComposerField {
                    label: match mode {
                        PrMode::BranchPr => "Description".to_string(),
                        PrMode::CoverLetter => "Cover Letter".to_string(),
                        PrMode::SinglePatch => "Patch / Unified Diff Content".to_string(),
                    },
                    required: true,
                    helper: Some(match mode {
                        PrMode::BranchPr => "Markdown description of changes in this branch.".to_string(),
                        PrMode::CoverLetter => "The first line is used as the title. Markdown supported.".to_string(),
                        PrMode::SinglePatch => "Paste the output of `git format-patch` or `git diff`.".to_string(),
                    }),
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
                                class: "w-full h-64 px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/50 resize-y",
                                placeholder: match mode {
                                    PrMode::SinglePatch => "Paste your git diff or patch content here...",
                                    _ => "Describe the changes in this pull request...\n\n- What problem does this solve?\n- How was it tested?",
                                },
                                value: "{content}",
                                oninput: move |e| content.set(e.value()),
                            }
                        } else if content.read().trim().is_empty() {
                            div { class: "min-h-48 p-4 bg-background border border-border rounded-xl text-sm text-muted-foreground italic",
                                "Nothing to preview yet."
                            }
                        } else if mode == PrMode::SinglePatch {
                            DiffViewer { content: content.read().clone(), is_cover_letter: false }
                        } else {
                            div { class: "min-h-48 p-4 bg-background border border-border rounded-xl",
                                CodeMarkdownBody { content: content.read().clone() }
                            }
                        }
                    }
                }
            }

            ComposerCard {
                title: Some("Metadata".to_string()),
                ComposerField { label: "Labels (optional)".to_string(),
                    ComposerTagChips {
                        tags: labels,
                        placeholder: "feature, refactor, bugfix…".to_string(),
                    }
                }
                ComposerField {
                    label: "Branch Name (optional)".to_string(),
                    helper: Some("Source branch name for this PR or patch.".to_string()),
                    input {
                        class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                        r#type: "text",
                        placeholder: "e.g., feature/my-branch",
                        value: "{branch_name}",
                        oninput: move |e| branch_name.set(e.value()),
                    }
                }
                ComposerField {
                    label: "Closes Issues (optional)".to_string(),
                    helper: Some("Comma-separated issue IDs (note1..., nevent1..., or 64-char hex).".to_string()),
                    input {
                        class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                        r#type: "text",
                        placeholder: "note1..., nevent1..., or 64-char hex event ID",
                        value: "{closes_issues}",
                        oninput: move |e| closes_issues.set(e.value()),
                    }
                }
            }

            NostrPublishOptionsBar {
                state: nostr_opts,
                caps: NostrOptionsCaps::CODE,
                event_kind,
                preview_tags,
                disabled: *is_publishing.read(),
            }
        }
    }
}
