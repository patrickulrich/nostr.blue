//! Pull Request Detail Page
//!
//! View a single NIP-34 Git patch (`1617`) or branch-based Pull Request (`1618`)
//! with Markdown description, comments, diff viewer, code reviews, and merge controls.
use super::ViewerHeader;
use crate::components::code::status_badge::StatusDisplayContext;
use crate::components::code::{
    CodeCommentThread, CodeMarkdownBody, CodeModerationMenu, DiffViewer, LabelPicker,
    PRReviewSection,
};
use crate::components::modal::DialogTitle;
use crate::components::{CodeStatusBadge, Modal, NoteFollowReportBanner, UserAvatar, WotAuthorCue};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::services::git_hosting::conflict_detection::{
    detect_conflicts, ConflictInfo, ConflictType,
};
use crate::services::git_hosting::pull_requests::{
    fetch_line_comments_by_id, publish_line_comment_by_id_with_side, LineComment,
};
use crate::services::git_hosting::reviews::fetch_pr_reviews;
use crate::services::git_hosting::{
    fetch_pr_comments_by_id, fetch_pull_request, fetch_repository, publish_label_overlay,
    publish_pr_comment_by_id, publish_pr_update_by_id, update_pr_status_by_id,
};
use crate::stores::{auth_store, nostr_client};
use crate::utils::format::truncate_commit;
use crate::utils::format_relative_time_or;
use crate::utils::nip34::{
    IssueStatus, PersistedReview, PullRequest, Repository, ReviewState,
};
use crate::utils::permissions;
use dioxus::prelude::*;
use std::collections::HashMap;

/// Richer approval status returned by the approval resource
#[derive(Clone, PartialEq, Default)]
struct ApprovalStatus {
    approved: u32,
    has_changes_requested: bool,
    fetch_error: bool,
}

/// PR detail tab
#[derive(Clone, Copy, PartialEq)]
enum PrTab {
    Conversation,
    FilesChanged,
}

fn build_maintainers(repo: &Repository) -> Vec<String> {
    let mut m = repo.maintainers.clone();
    if !m.contains(&repo.pubkey) {
        m.push(repo.pubkey.clone());
    }
    m
}

/// Pull request detail page component
#[component]
pub fn CodePullViewer(note_id: String) -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let mut pr_result = use_signal(|| None::<Result<PullRequest, String>>);
    let mut refresh_trigger = use_signal(|| 0u32);
    let pr_gen = use_stale_guard();
    let trigger = *refresh_trigger.read();
    use_effect(use_reactive(
        (&note_id, &trigger),
        move |(note_id, _trigger)| {
            let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
            if !client_initialized {
                return;
            }
            let generation = pr_gen.bump();
            pr_result.set(None);
            spawn(async move {
                let result = fetch_pull_request(&note_id).await;
                if pr_gen.current() == generation {
                    pr_result.set(Some(result));
                }
            });
        },
    ));
    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            ViewerHeader {
                back_to: Some(crate::route_paths::code_home().into()),
                title: "Pull Request".to_string(),
                title_icon: Some(rsx! {
                    crate::components::icons::PullRequestIcon { class: "w-5 h-5".to_string() }
                }),
            }
            div { class: "max-w-5xl mx-auto p-3 sm:p-4",
                if !*nostr_client::CLIENT_INITIALIZED.read()
                    || pr_result.read().is_none()
                {
                    LoadingSkeleton {}
                } else {
                    match pr_result.read().as_ref() {
                        Some(Ok(pr)) => rsx! {
                            PRContent {
                                pr: pr.clone(),
                                is_authenticated: auth.is_authenticated,
                                user_pubkey: auth.pubkey.clone().unwrap_or_default(),
                                on_pr_updated: move |_| {
                                    refresh_trigger.with_mut(|v| *v = v.wrapping_add(1));
                                },
                            }
                        },
                        Some(Err(e)) => rsx! {
                            ErrorState {
                                message: e.clone(),
                                on_retry: move |_| refresh_trigger.with_mut(|v| *v = v.wrapping_add(1)),
                            }
                        },
                        None => rsx! {
                            LoadingSkeleton {}
                        },
                    }
                }
            }
        }
    }
}

#[component]
fn PRContent(
    pr: PullRequest,
    is_authenticated: bool,
    user_pubkey: String,
    on_pr_updated: EventHandler,
) -> Element {
    let open = use_signal(|| true);
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let can_write = is_authenticated && has_signer;
    let pr_id = pr.event_id.clone();
    let pr_pubkey = pr.pubkey.clone();
    let mut display_status = use_signal(|| pr.status);
    use_effect(use_reactive(&pr.status, move |status| {
        display_status.set(status);
    }));
    let mut display_labels = use_signal(|| pr.labels.clone());
    use_effect(use_reactive(&pr.labels, move |labels| {
        display_labels.set(labels);
    }));
    let mut editing_labels = use_signal(|| false);
    let mut draft_labels = use_signal(|| pr.labels.clone());
    let mut label_error = use_signal(|| None::<String>);
    let mut is_saving_labels = use_signal(|| false);

    // Queue author profile fetch & read reactively
    let pr_pubkey_for_profile = pr.pubkey.clone();
    use_effect(use_reactive(&pr_pubkey_for_profile, move |pk| {
        crate::stores::profiles::queue_profile_request(pk);
    }));
    let author_profile = crate::stores::profiles::get_cached_profile_tracked(&pr.pubkey);
    let author_name = author_profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .unwrap_or_else(|| pr.pubkey_display());

    // Fetch repository for permission checks
    let mut repo = use_signal(|| None::<Repository>);
    let repo_gen = use_stale_guard();
    let repo_naddr = pr.repository_naddr.clone();
    use_effect(use_reactive(&repo_naddr, move |naddr| {
        let generation = repo_gen.bump();
        repo.set(None);
        if naddr.is_empty() {
            return;
        }
        spawn(async move {
            if let Ok(r) = fetch_repository(&naddr).await
                && repo_gen.current() == generation
            {
                repo.set(Some(r));
            }
        });
    }));

    let can_update_status = can_write
        && repo
            .read()
            .as_ref()
            .map(|r| permissions::can_change_status(&user_pubkey, r, &pr.pubkey))
            .unwrap_or(user_pubkey == pr.pubkey);
    let required_approvals = repo
        .read()
        .as_ref()
        .map(|r| r.required_approvals)
        .unwrap_or(0);

    // Fetch reviews reactively on pr_id, pr_pubkey, repo, and reviews_gen
    let reviews_gen = use_stale_guard();
    let approval_status = use_resource(use_reactive(
        (&pr_id, &pr_pubkey),
        move |(id, pr_author)| {
            let _ = reviews_gen.track();
            let maintainer_set: Vec<String> = repo
                .read()
                .as_ref()
                .map(build_maintainers)
                .unwrap_or_default();
            async move {
                // Fail-closed until the repository's maintainer list is known
                if maintainer_set.is_empty() {
                    return ApprovalStatus::default();
                }
                match fetch_pr_reviews(&id).await {
                    Ok(reviews) => {
                        let mut latest: HashMap<&str, &PersistedReview> = HashMap::new();
                        // Filter out PR author's own reviews — authors cannot self-approve
                        for r in reviews.iter().filter(|r| r.pubkey != pr_author) {
                            match latest.get(r.pubkey.as_str()) {
                                Some(existing) if existing.created_at > r.created_at => {}
                                _ => {
                                    latest.insert(r.pubkey.as_str(), r);
                                }
                            }
                        }
                        let approved = latest
                            .values()
                            .filter(|r| {
                                r.state == ReviewState::Approved
                                    && maintainer_set.contains(&r.pubkey)
                            })
                            .count() as u32;
                        let has_changes_requested = latest.values().any(|r| {
                            r.state == ReviewState::ChangesRequested
                                && maintainer_set.contains(&r.pubkey)
                        });
                        ApprovalStatus {
                            approved,
                            has_changes_requested,
                            fetch_error: false,
                        }
                    }
                    Err(_) => ApprovalStatus {
                        approved: 0,
                        has_changes_requested: false,
                        fetch_error: true,
                    },
                }
            }
        },
    ));

    let has_enough_approvals = required_approvals == 0
        || approval_status
            .read()
            .as_ref()
            .map(|status| status.approved >= required_approvals && !status.has_changes_requested)
            .unwrap_or(false);

    let can_merge = can_write
        && has_enough_approvals
        && repo
            .read()
            .as_ref()
            .map(|r| permissions::can_merge(&user_pubkey, r))
            .unwrap_or(false);

    let maintainers: Vec<String> = repo
        .read()
        .as_ref()
        .map(build_maintainers)
        .unwrap_or_default();

    let is_pr_author = can_write && user_pubkey == pr.pubkey;

    let mut active_tab = use_signal(|| PrTab::Conversation);
    let mut new_comment = use_signal(String::new);
    let mut is_submitting = use_signal(|| false);
    let mut comment_error = use_signal(|| None::<String>);
    let mut is_updating_status = use_signal(|| false);
    let mut status_error = use_signal(|| None::<String>);
    let mut show_merge_confirm = use_signal(|| false);
    let mut show_update_form = use_signal(|| false);
    let mut update_content = use_signal(String::new);
    let mut update_commit = use_signal(String::new);
    let mut update_parent = use_signal(String::new);
    let mut is_submitting_update = use_signal(|| false);
    let mut update_error = use_signal(|| None::<String>);

    let comments_gen = use_stale_guard();
    let comments = use_resource(use_reactive(&pr_id, move |id| {
        let _gen = comments_gen.track();
        async move { fetch_pr_comments_by_id(&id).await }
    }));

    // Fetch line-level comments for the Files Changed tab
    let mut line_comments: Signal<Vec<LineComment>> = use_signal(Vec::new);
    let mut line_comment_error = use_signal(|| None::<String>);
    let line_comments_gen = use_stale_guard();
    use_effect(use_reactive(&pr_id, move |id| {
        let generation = line_comments_gen.bump();
        line_comments.set(Vec::new());
        line_comment_error.set(None);
        spawn(async move {
            match fetch_line_comments_by_id(&id).await {
                Ok(lcs) => {
                    if line_comments_gen.current() == generation {
                        line_comments.set(lcs);
                    }
                }
                Err(e) => {
                    if line_comments_gen.current() == generation {
                        line_comment_error.set(Some(e));
                    }
                }
            }
        });
    }));

    // Stable callback for DiffViewer (supports both old & new line comments)
    let pr_id_for_lc = pr_id.clone();
    let pr_author_for_lc = pr_pubkey.clone();
    let handle_line_comment_with_side = use_callback(
        move |(file, line_num, side, text): (String, usize, String, String)| {
            let id = pr_id_for_lc.clone();
            let author = pr_author_for_lc.clone();
            line_comment_error.set(None);
            let generation = line_comments_gen.bump();
            spawn(async move {
                match publish_line_comment_by_id_with_side(
                    &id,
                    &author,
                    &text,
                    &file,
                    line_num,
                    Some(side.as_str()),
                )
                .await
                {
                    Ok(_) => match fetch_line_comments_by_id(&id).await {
                        Ok(lcs) => {
                            if line_comments_gen.current() == generation {
                                line_comments.set(lcs);
                            }
                        }
                        Err(e) => {
                            if line_comments_gen.current() == generation {
                                line_comment_error.set(Some(format!(
                                    "Comment published but failed to refresh: {e}"
                                )));
                            }
                        }
                    },
                    Err(e) => {
                        if line_comments_gen.current() == generation {
                            line_comment_error.set(Some(format!(
                                "Failed to publish line comment: {e}"
                            )));
                        }
                    }
                }
            });
        },
    );

    let handle_status_change = {
        let pr_id = pr_id.clone();
        move |new_status: IssueStatus| {
            if *is_updating_status.peek() {
                return;
            }
            is_updating_status.set(true);
            let id = pr_id.clone();
            spawn(async move {
                match update_pr_status_by_id(&id, new_status).await {
                    Ok(_) => {
                        display_status.set(new_status);
                        status_error.set(None);
                    }
                    Err(e) => {
                        status_error.set(Some(format!("Failed to update status: {e}")));
                    }
                }
                is_updating_status.set(false);
            });
        }
    };

    let handle_merge = {
        let mut handler = handle_status_change.clone();
        move |_| {
            if *is_updating_status.peek() {
                return;
            }
            show_merge_confirm.set(false);
            handler(IssueStatus::Applied);
        }
    };

    let handle_submit_comment = {
        let pr_id = pr_id.clone();
        let pr_author = pr_pubkey.clone();
        move |_| {
            let content = new_comment.read().clone();
            if content.trim().is_empty() || *is_submitting.peek() {
                return;
            }
            is_submitting.set(true);
            comment_error.set(None);
            let id = pr_id.clone();
            let author = pr_author.clone();
            spawn(async move {
                match publish_pr_comment_by_id(&id, &author, &content).await {
                    Ok(_) => {
                        new_comment.set(String::new());
                        comments_gen.bump();
                    }
                    Err(e) => {
                        comment_error.set(Some(e));
                    }
                }
                is_submitting.set(false);
            });
        }
    };

    let handle_submit_update = {
        let pr_id = pr_id.clone();
        let repo_naddr = pr.repository_naddr.clone();
        move |_| {
            if *is_submitting_update.peek() {
                return;
            }
            let content = update_content.read().clone();
            let commit = update_commit.read().trim().to_string();
            let parent = update_parent.read().trim().to_string();
            let id = pr_id.clone();
            let naddr = repo_naddr.clone();
            if content.trim().is_empty() && commit.is_empty() {
                update_error.set(Some(
                    "Provide updated patch content or a new tip commit hash".to_string(),
                ));
                return;
            }
            if !commit.is_empty()
                && (!matches!(commit.len(), 40 | 64)
                    || !commit.chars().all(|c| c.is_ascii_hexdigit()))
            {
                update_error.set(Some(
                    "Commit hash must be a 40 or 64-character hex string".to_string(),
                ));
                return;
            }
            if !parent.is_empty()
                && (!matches!(parent.len(), 40 | 64)
                    || !parent.chars().all(|c| c.is_ascii_hexdigit()))
            {
                update_error.set(Some(
                    "Parent commit must be a 40 or 64-character hex string".to_string(),
                ));
                return;
            }
            is_submitting_update.set(true);
            update_error.set(None);
            spawn(async move {
                let commit_opt = (!commit.is_empty()).then_some(commit.as_str());
                let parent_opt = (!parent.is_empty()).then_some(parent.as_str());
                match publish_pr_update_by_id(&id, &naddr, &content, commit_opt, parent_opt).await {
                    Ok(_) => {
                        show_update_form.set(false);
                        update_content.set(String::new());
                        update_commit.set(String::new());
                        update_parent.set(String::new());
                        on_pr_updated.call(());
                    }
                    Err(e) => {
                        update_error.set(Some(e));
                    }
                }
                is_submitting_update.set(false);
            });
        }
    };

    let display_title = pr.display_title();
    let current_tab = *active_tab.read();
    let loaded_comment_count = match comments.read().as_ref() {
        Some(Ok(list)) => list.len(),
        _ => pr.comment_count as usize,
    };

    // Keyboard navigation on WAI-ARIA tablist (Left/Right/Home/End)
    let handle_tablist_keydown = move |evt: KeyboardEvent| match evt.key() {
        Key::ArrowLeft | Key::ArrowRight => {
            evt.prevent_default();
            let next = match *active_tab.peek() {
                PrTab::Conversation => PrTab::FilesChanged,
                PrTab::FilesChanged => PrTab::Conversation,
            };
            active_tab.set(next);
        }
        Key::Home => {
            evt.prevent_default();
            active_tab.set(PrTab::Conversation);
        }
        Key::End => {
            evt.prevent_default();
            active_tab.set(PrTab::FilesChanged);
        }
        _ => {}
    };

    let show_conversation_body = !pr.content.trim().is_empty()
        && (pr.is_cover_letter || pr.is_branch_pr() || !pr.content.contains("diff --git"));

    rsx! {
        div { class: "space-y-6",
            NoteFollowReportBanner { event_id: pr.event_id.clone() }
            // Header section
            div { class: "space-y-4",
                div { class: "flex items-start justify-between gap-4",
                    h1 { class: "text-xl font-semibold", "{display_title}" }
                    div { class: "flex items-center gap-2 shrink-0",
                        {
                            #[cfg(feature = "ai_chat")]
                            {
                                let ai_title = display_title.clone();
                                let ai_diff: String = pr.content.chars().take(4000).collect();
                                let ai_id = pr_id.clone();
                                let ai_branch = pr.branch_name.clone();
                                rsx! {
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1 px-2.5 py-1 text-xs font-medium rounded-lg bg-primary/10 text-primary hover:bg-primary/20 transition cursor-pointer",
                                        onclick: move |_| {
                                            nostrblue_core::lifecycle::open_quick_ai_payload(
                                                nostrblue_core::lifecycle::QuickAiPayload {
                                                    kind: nostrblue_core::lifecycle::AiContextKind::CodePullRequest,
                                                    title: ai_title.clone(),
                                                    subtitle: ai_branch.clone().map(|b| format!("Branch: {b}")),
                                                    excerpt: ai_diff.lines().take(4).collect::<Vec<_>>().join(" "),
                                                    system_context: format!(
                                                        "NIP-34 Pull Request / Patch ({ai_id}):\nTitle: {ai_title}\n\n```diff\n{ai_diff}\n```"
                                                    ),
                                                    source_path: Some(crate::route_paths::code_pull_detail(&(ai_id.clone()))),
                                                    suggested_prompts: vec![
                                                        nostrblue_core::lifecycle::AiQuickPrompt::new(
                                                            "Summarize diff",
                                                            "Summarize what this pull request changes and why.",
                                                        ),
                                                        nostrblue_core::lifecycle::AiQuickPrompt::new(
                                                            "Review for bugs",
                                                            "Review this patch for logic bugs, security issues, and regressions.",
                                                        ),
                                                        nostrblue_core::lifecycle::AiQuickPrompt::new(
                                                            "Suggest tests",
                                                            "What unit or integration tests should cover these changes?",
                                                        ),
                                                    ],
                                                    auto_prompt: None,
                                                },
                                            );
                                        },
                                        crate::components::icons::SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                                        span { "Review with AI" }
                                    }
                                }
                            }
                            #[cfg(not(feature = "ai_chat"))]
                            {
                                rsx! {}
                            }
                        }
                        CodeStatusBadge {
                            status: *display_status.read(),
                            context: StatusDisplayContext::PullRequest,
                        }
                        CodeModerationMenu {
                            event_id: pr.event_id.clone(),
                            author_pubkey: pr.pubkey.clone(),
                            is_own: user_pubkey.eq_ignore_ascii_case(&pr.pubkey),
                        }
                    }
                }
                div { class: "flex flex-wrap gap-2",
                    if pr.is_branch_pr() {
                        span { class: "px-2 py-0.5 text-xs rounded-full bg-blue-500/10 text-blue-600 dark:text-blue-400 border border-blue-500/20",
                            "Pull Request"
                        }
                    } else if pr.is_cover_letter {
                        span { class: "px-2 py-0.5 text-xs rounded-full bg-purple-500/10 text-purple-600 dark:text-purple-400 border border-purple-500/20",
                            "Cover Letter"
                        }
                    } else {
                        span { class: "px-2 py-0.5 text-xs rounded-full bg-emerald-500/10 text-emerald-600 dark:text-emerald-400 border border-emerald-500/20",
                            "Patch"
                        }
                    }
                }
                div { class: "flex items-center gap-2.5 flex-wrap",
                    Link {
                        to: crate::route_paths::profile(&(crate::utils::nips::nip19_urls::profile_route_id(&pr.pubkey))),
                        class: "flex items-center gap-2 hover:underline",
                        UserAvatar {
                            picture: author_profile.as_ref().and_then(|p| p.picture.clone()),
                            name: author_name.clone(),
                            class: "w-6 h-6 rounded-full shrink-0".to_string(),
                            author_pubkey: Some(pr.pubkey.clone()),
                        }
                        span { class: "text-sm font-medium", "{author_name}" }
                    }
                    WotAuthorCue { author_pubkey: pr.pubkey.clone() }
                    span { class: "text-sm text-muted-foreground",
                        "opened "
                        {format_relative_time_or(pr.created_at, "Unknown")}
                    }
                }
                if let Some(branch) = &pr.branch_name {
                    div { class: "flex items-center gap-2 text-sm",
                        span { class: "text-muted-foreground", "Branch:" }
                        code { class: "px-2 py-0.5 bg-muted rounded font-mono text-xs",
                            "{branch}"
                        }
                    }
                }
                if let Some(commit) = &pr.commit {
                    div { class: "flex items-center gap-2 text-sm",
                        span { class: "text-muted-foreground", "Commit:" }
                        code { class: "px-2 py-0.5 bg-muted rounded font-mono text-xs",
                            "{truncate_commit(commit)}"
                        }
                    }
                }
                if let Some(parent) = &pr.parent_commit {
                    div { class: "flex items-center gap-2 text-sm",
                        span { class: "text-muted-foreground", "Parent:" }
                        code { class: "px-2 py-0.5 bg-muted rounded font-mono text-xs",
                            "{truncate_commit(parent)}"
                        }
                    }
                }
                if !display_labels.read().is_empty() || can_update_status {
                    div { class: "space-y-2",
                        div { class: "flex flex-wrap items-center gap-2",
                            for label in display_labels.read().iter() {
                                span {
                                    key: "{label}",
                                    class: "px-2 py-0.5 text-xs rounded-full bg-blue-500/10 text-blue-600 dark:text-blue-400 border border-blue-500/20",
                                    "{label}"
                                }
                            }
                            if can_update_status {
                                button {
                                    r#type: "button",
                                    class: "text-xs font-medium text-primary hover:underline cursor-pointer",
                                    onclick: move |_| {
                                        let next = !*editing_labels.peek();
                                        if next {
                                            draft_labels.set(display_labels.peek().clone());
                                            label_error.set(None);
                                        }
                                        editing_labels.set(next);
                                    },
                                    if *editing_labels.read() { "Done" } else { "Edit Labels" }
                                }
                            }
                        }
                        if *editing_labels.read() {
                            div { class: "p-3 rounded-xl border border-border bg-card space-y-2 max-w-md",
                                LabelPicker {
                                    selected_labels: draft_labels.read().clone(),
                                    existing_labels: display_labels.read().clone(),
                                    on_change: move |next| draft_labels.set(next),
                                }
                                if let Some(ref err) = *label_error.read() {
                                    p { class: "text-xs text-destructive", "{err}" }
                                }
                                div { class: "flex justify-end gap-2",
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1.5 text-xs rounded-lg border border-border hover:bg-accent transition cursor-pointer",
                                        disabled: *is_saving_labels.read(),
                                        onclick: move |_| editing_labels.set(false),
                                        "Cancel"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1.5 text-xs font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 transition cursor-pointer",
                                        disabled: *is_saving_labels.read() || draft_labels.read().is_empty(),
                                        onclick: {
                                            let id = pr_id.clone();
                                            let naddr = pr.repository_naddr.clone();
                                            move |_| {
                                                if *is_saving_labels.peek() {
                                                    return;
                                                }
                                                let next_labels = draft_labels.peek().clone();
                                                if next_labels.is_empty() {
                                                    return;
                                                }
                                                is_saving_labels.set(true);
                                                label_error.set(None);
                                                let id = id.clone();
                                                let naddr = naddr.clone();
                                                spawn(async move {
                                                    let res: Result<(), String> = async {
                                                        let target_eid = nostr::event::EventId::from_hex(&id)
                                                            .map_err(|e| format!("Invalid PR ID: {e}"))?;
                                                        let repo_coord = crate::utils::nip34::decode_naddr(&naddr).ok();
                                                        let refs: Vec<&str> = next_labels.iter().map(String::as_str).collect();
                                                        publish_label_overlay(target_eid, repo_coord.as_ref(), &refs).await?;
                                                        Ok(())
                                                    }
                                                    .await;
                                                    match res {
                                                        Ok(()) => {
                                                            display_labels.set(next_labels);
                                                            editing_labels.set(false);
                                                            label_error.set(None);
                                                        }
                                                        Err(e) => {
                                                            label_error.set(Some(format!("Failed to save labels: {e}")));
                                                        }
                                                    }
                                                    is_saving_labels.set(false);
                                                });
                                            }
                                        },
                                        if *is_saving_labels.read() { "Saving..." } else { "Save Labels" }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Status error display
            if let Some(err) = status_error.read().as_ref() {
                div { class: "p-3 bg-destructive/10 border border-destructive/20 rounded-lg text-sm text-destructive",
                    "{err}"
                }
            }

            // Status actions
            if can_update_status || can_merge {
                div { class: "flex flex-wrap gap-2",
                    if can_merge && matches!(*display_status.read(), IssueStatus::Open | IssueStatus::Draft) {
                        button {
                            r#type: "button",
                            class: "px-4 py-2 text-sm font-medium bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition disabled:opacity-50 flex items-center gap-2",
                            disabled: *is_updating_status.read(),
                            onclick: move |_| show_merge_confirm.set(true),
                            crate::components::icons::CodeBracketIcon { class: "w-4 h-4".to_string() }
                            "Merge Pull Request"
                        }
                    }
                    if can_update_status && *display_status.read() != IssueStatus::Closed && *display_status.read() != IssueStatus::Applied {
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 text-sm bg-destructive/10 text-destructive rounded-lg hover:bg-destructive/20 transition disabled:opacity-50",
                            disabled: *is_updating_status.read(),
                            onclick: {
                                let mut handler = handle_status_change.clone();
                                move |_| handler(IssueStatus::Closed)
                            },
                            "Close PR"
                        }
                    }
                    if can_update_status && *display_status.read() == IssueStatus::Closed {
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 text-sm bg-primary/10 text-primary rounded-lg hover:bg-primary/20 transition disabled:opacity-50",
                            disabled: *is_updating_status.read(),
                            onclick: {
                                let mut handler = handle_status_change.clone();
                                move |_| handler(IssueStatus::Open)
                            },
                            "Reopen PR"
                        }
                    }
                }
            }

            // Approval requirement notice
            if required_approvals > 0 && *display_status.read() != IssueStatus::Applied {
                {
                    let status = approval_status.read();
                    let status_ref = status.as_ref();
                    let current_approvals = status_ref.map(|s| s.approved).unwrap_or(0);
                    let changes_requested = status_ref.map(|s| s.has_changes_requested).unwrap_or(false);
                    let has_fetch_error = status_ref.map(|s| s.fetch_error).unwrap_or(false);
                    let met = current_approvals >= required_approvals && !changes_requested;
                    let color_class = if changes_requested {
                        "bg-destructive/10 border-destructive/20 text-destructive"
                    } else if met {
                        "bg-emerald-500/10 border-emerald-500/20 text-emerald-700 dark:text-emerald-400"
                    } else {
                        "bg-amber-500/10 border-amber-500/20 text-amber-700 dark:text-amber-400"
                    };
                    rsx! {
                        div { class: "p-3 rounded-lg border text-sm {color_class}",
                            if has_fetch_error {
                                "Unable to fetch review status. Approval data may be incomplete."
                            } else if changes_requested {
                                "Changes requested — resolve feedback before merging ({current_approvals}/{required_approvals} approvals)"
                            } else if met {
                                "Approval requirement met ({current_approvals}/{required_approvals})"
                            } else {
                                "Requires {required_approvals} approval(s) to merge ({current_approvals}/{required_approvals})"
                            }
                        }
                    }
                }
            }

            // Conflict detection banner
            if *display_status.read() == IssueStatus::Open || *display_status.read() == IssueStatus::Draft {
                if let Some(parent) = &pr.parent_commit {
                    ConflictDetectionBanner {
                        parent_commit: parent.clone(),
                        diff_content: pr.content.clone(),
                        repo: repo().clone(),
                    }
                }
            }

            // Update PR button (author only)
            if is_pr_author && *display_status.read() != IssueStatus::Applied && *display_status.read() != IssueStatus::Closed {
                if !*show_update_form.read() {
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 text-sm bg-accent text-foreground rounded-lg hover:bg-accent/80 transition flex items-center gap-1.5",
                        onclick: move |_| show_update_form.set(true),
                        crate::components::icons::EditIcon { class: "w-4 h-4".to_string() }
                        "Update PR"
                    }
                } else {
                    div { class: "border border-border rounded-lg p-4 space-y-3",
                        h4 { class: "text-sm font-medium", "Push Update (Kind 1619)" }
                        if let Some(err) = update_error.read().as_ref() {
                            div { class: "text-xs text-destructive", "{err}" }
                        }
                        textarea {
                            class: "w-full h-32 px-3 py-2 bg-muted rounded-lg text-sm focus:outline-none focus:ring-1 focus:ring-primary resize-y",
                            placeholder: "Updated patch content or description...",
                            value: "{update_content}",
                            oninput: move |e| update_content.set(e.value()),
                        }
                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                            input {
                                class: "px-3 py-2 bg-muted rounded-lg text-sm focus:outline-none focus:ring-1 focus:ring-primary font-mono",
                                r#type: "text",
                                placeholder: "New commit hash (optional)",
                                value: "{update_commit}",
                                oninput: move |e| update_commit.set(e.value()),
                            }
                            input {
                                class: "px-3 py-2 bg-muted rounded-lg text-sm focus:outline-none focus:ring-1 focus:ring-primary font-mono",
                                r#type: "text",
                                placeholder: "Merge-base / parent commit (optional)",
                                value: "{update_parent}",
                                oninput: move |e| update_parent.set(e.value()),
                            }
                        }
                        div { class: "flex justify-end gap-2",
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 text-sm text-muted-foreground hover:text-foreground transition",
                                onclick: move |_| show_update_form.set(false),
                                "Cancel"
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1.5 text-sm bg-primary text-primary-foreground rounded-lg hover:opacity-90 transition disabled:opacity-50",
                                disabled: *is_submitting_update.read(),
                                onclick: handle_submit_update,
                                if *is_submitting_update.read() {
                                    "Submitting..."
                                } else {
                                    "Submit Update"
                                }
                            }
                        }
                    }
                }
            }

            // Merge confirmation modal
            if *show_merge_confirm.read() {
                Modal {
                    open: open,
                    class: "bg-background rounded-xl p-6 max-w-md mx-4 shadow-lg".to_string(),
                    on_close: move |_| {
                        if !*is_updating_status.peek() {
                            show_merge_confirm.set(false);
                        }
                    },
                    DialogTitle { class: "text-lg font-semibold mb-2", "Merge Pull Request" }
                    p { class: "text-sm text-muted-foreground mb-4",
                        "This will mark the pull request as merged (Applied). This action publishes a status event to Nostr relays."
                    }
                    div { class: "flex justify-end gap-3",
                        button {
                            r#type: "button",
                            class: "px-4 py-2 text-sm text-muted-foreground hover:text-foreground transition",
                            disabled: *is_updating_status.read(),
                            onclick: move |_| show_merge_confirm.set(false),
                            "Cancel"
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 text-sm font-medium bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition disabled:opacity-50",
                            disabled: *is_updating_status.read(),
                            onclick: handle_merge,
                            if *is_updating_status.read() { "Merging..." } else { "Confirm Merge" }
                        }
                    }
                }
            }

            // Tab navigation (with Left/Right/Home/End keyboard handling)
            div {
                class: "flex items-center gap-1 border-b border-border",
                role: "tablist",
                onkeydown: handle_tablist_keydown,
                button {
                    r#type: "button",
                    class: if current_tab == PrTab::Conversation {
                        "flex items-center gap-1.5 px-4 py-2.5 text-sm font-medium border-b-2 border-primary text-foreground -mb-px"
                    } else {
                        "flex items-center gap-1.5 px-4 py-2.5 text-sm text-muted-foreground hover:text-foreground hover:bg-accent/50 transition -mb-px border-b-2 border-transparent"
                    },
                    role: "tab",
                    id: "pr-tab-conversation",
                    aria_selected: if current_tab == PrTab::Conversation { "true" } else { "false" },
                    tabindex: if current_tab == PrTab::Conversation { "0" } else { "-1" },
                    aria_controls: "pr-panel-conversation",
                    onclick: move |_| active_tab.set(PrTab::Conversation),
                    crate::components::icons::CommentIcon { class: "w-4 h-4".to_string() }
                    "Conversation"
                    span { class: "ml-1 px-1.5 py-0.5 text-xs rounded-full bg-muted text-muted-foreground",
                        "{loaded_comment_count}"
                    }
                }
                button {
                    r#type: "button",
                    class: if current_tab == PrTab::FilesChanged {
                        "flex items-center gap-1.5 px-4 py-2.5 text-sm font-medium border-b-2 border-primary text-foreground -mb-px"
                    } else {
                        "flex items-center gap-1.5 px-4 py-2.5 text-sm text-muted-foreground hover:text-foreground hover:bg-accent/50 transition -mb-px border-b-2 border-transparent"
                    },
                    role: "tab",
                    id: "pr-tab-files-changed",
                    aria_selected: if current_tab == PrTab::FilesChanged { "true" } else { "false" },
                    tabindex: if current_tab == PrTab::FilesChanged { "0" } else { "-1" },
                    aria_controls: "pr-panel-files-changed",
                    onclick: move |_| active_tab.set(PrTab::FilesChanged),
                    crate::components::icons::FileSheetIcon { class: "w-4 h-4".to_string() }
                    "Files Changed"
                }
            }

            // Tab content
            match current_tab {
                PrTab::Conversation => rsx! {
                    div {
                        role: "tabpanel",
                        id: "pr-panel-conversation",
                        aria_labelledby: "pr-tab-conversation",
                        div { class: "grid grid-cols-1 lg:grid-cols-3 gap-6",
                            // Main content: PR description + comments
                            div { class: "lg:col-span-2 space-y-4",
                                if show_conversation_body {
                                    div { class: "p-4 border border-border rounded-xl bg-card",
                                        CodeMarkdownBody { content: pr.content.clone() }
                                    }
                                }
                                match &*comments.read() {
                                    Some(Ok(comment_list)) => rsx! {
                                        CodeCommentThread {
                                            comments: comment_list.clone(),
                                            root_author_pubkey: pr.pubkey.clone(),
                                            repo: repo.read().clone(),
                                        }
                                    },
                                    Some(Err(e)) => rsx! {
                                        p { class: "text-sm text-destructive", "Failed to load comments: {e}" }
                                    },
                                    None => rsx! {
                                        div { class: "space-y-3",
                                            for i in 0..2 {
                                                div {
                                                    key: "{i}",
                                                    class: "p-3 border border-border rounded-lg animate-pulse",
                                                    div { class: "h-4 bg-muted rounded w-1/4 mb-2" }
                                                    div { class: "h-3 bg-muted rounded w-3/4" }
                                                }
                                            }
                                        }
                                    },
                                }
                                // Comment form
                                if can_write {
                                    div { class: "border border-border rounded-lg overflow-hidden",
                                        textarea {
                                            class: "w-full p-3 text-sm bg-background resize-none focus:outline-none focus-visible:ring-2 focus-visible:ring-ring focus-visible:ring-offset-2",
                                            placeholder: "Write a comment (Markdown supported)...",
                                            rows: 3,
                                            value: "{new_comment}",
                                            oninput: move |e| new_comment.set(e.value()),
                                        }
                                        div { class: "px-3 py-2 bg-muted/50 border-t border-border flex items-center justify-between",
                                            if let Some(error) = comment_error.read().as_ref() {
                                                span { class: "text-xs text-destructive", "{error}" }
                                            } else {
                                                span { class: "text-xs text-muted-foreground", "Markdown supported" }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "px-3 py-1.5 text-sm bg-primary text-primary-foreground rounded-lg hover:opacity-90 transition disabled:opacity-50",
                                                disabled: *is_submitting.read() || new_comment.read().trim().is_empty(),
                                                onclick: handle_submit_comment,
                                                if *is_submitting.read() {
                                                    "Submitting..."
                                                } else {
                                                    "Comment"
                                                }
                                            }
                                        }
                                    }
                                } else if is_authenticated {
                                    div { class: "p-4 bg-muted rounded-lg text-center",
                                        p { class: "text-sm text-muted-foreground", "Connect your signer to leave a comment" }
                                    }
                                } else {
                                    div { class: "p-4 bg-muted rounded-lg text-center",
                                        p { class: "text-sm text-muted-foreground", "Sign in to leave a comment" }
                                    }
                                }
                            }

                            // Sidebar: reviews
                            div { class: "space-y-4",
                                PRReviewSection {
                                    pr_id: pr_id.clone(),
                                    pr_pubkey: pr_pubkey.clone(),
                                    maintainers: maintainers.clone(),
                                    user_pubkey: user_pubkey.clone(),
                                    is_authenticated: can_write,
                                    required_approvals: Some(required_approvals),
                                    on_review_submitted: move |_| {
                                        reviews_gen.bump();
                                    },
                                }

                                // Linked issues
                                if !pr.linked_issues.is_empty() {
                                    div { class: "border border-border rounded-lg p-3",
                                        h4 { class: "text-xs font-medium text-muted-foreground mb-2", "Linked Issues" }
                                        div { class: "space-y-1",
                                            for issue_id in pr.linked_issues.iter() {
                                                Link {
                                                    key: "{issue_id}",
                                                    to: crate::route_paths::code_issue_detail(&(issue_id.clone())),
                                                    class: "flex items-center gap-2 text-sm text-primary hover:underline",
                                                    crate::components::icons::InfoCircleIcon { class: "w-3 h-3 shrink-0".to_string() }
                                                    span { class: "font-mono text-xs truncate",
                                                        "Closes #{issue_id.chars().take(8).collect::<String>()}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                // Repository link
                                if !pr.repository_naddr.is_empty() {
                                    div { class: "border border-border rounded-lg p-3",
                                        h4 { class: "text-xs font-medium text-muted-foreground mb-2", "Repository" }
                                        Link {
                                            to: crate::route_paths::code_repo(&(pr.repository_naddr.clone())),
                                            class: "text-sm text-primary hover:underline",
                                            {repo.read().as_ref().map(|r| r.display_name().to_string()).unwrap_or_else(|| "View Repository".to_string())}
                                        }
                                    }
                                }
                            }
                        }
                    }
                },
                PrTab::FilesChanged => rsx! {
                    div {
                        role: "tabpanel",
                        id: "pr-panel-files-changed",
                        aria_labelledby: "pr-tab-files-changed",
                        if let Some(err) = line_comment_error.read().as_ref() {
                            div { class: "mb-4 p-3 bg-destructive/10 border border-destructive/20 rounded-lg text-sm text-destructive",
                                "{err}"
                            }
                        }
                        DiffViewer {
                            content: pr.content.clone(),
                            is_cover_letter: pr.is_cover_letter,
                            pr_event_id: Some(pr_id.clone()),
                            line_comments: line_comments.read().clone(),
                            on_line_comment_with_side: if can_write { Some(handle_line_comment_with_side) } else { None },
                        }
                    }
                },
            }

            // Footer
            div { class: "pt-4 border-t border-border text-xs text-muted-foreground space-y-1",
                p { "Event ID: {pr.event_id}" }
            }
        }
    }
}

#[component]
fn ErrorState(message: String, on_retry: EventHandler<MouseEvent>) -> Element {
    rsx! {
        div { class: "nb-orb-surface rounded-2xl border border-destructive/30 p-8 text-center space-y-4 max-w-lg mx-auto",
            div { class: "w-14 h-14 mx-auto rounded-full bg-destructive/10 flex items-center justify-center",
                crate::components::icons::InfoCircleIcon { class: "w-7 h-7 text-destructive".to_string() }
            }
            h3 { class: "font-semibold text-lg", "Pull Request Not Found" }
            p { class: "text-muted-foreground text-sm", "{message}" }
            div { class: "flex items-center justify-center gap-2",
                button {
                    r#type: "button",
                    class: "px-4 py-2 text-sm font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                    onclick: move |e| on_retry.call(e),
                    "Retry"
                }
                Link {
                    to: crate::route_paths::code_home(),
                    class: "px-4 py-2 text-sm rounded-lg border border-border hover:bg-accent transition",
                    "Back to Code"
                }
            }
        }
    }
}

#[component]
fn LoadingSkeleton() -> Element {
    rsx! {
        div { class: "space-y-6 animate-pulse",
            div { class: "space-y-4",
                div { class: "h-6 bg-muted rounded w-2/3" }
                div { class: "flex items-center gap-3",
                    div { class: "w-6 h-6 rounded-full bg-muted" }
                    div { class: "h-4 bg-muted rounded w-24" }
                    div { class: "h-4 bg-muted rounded w-20" }
                }
            }
            div { class: "h-48 bg-muted rounded-lg" }
            div { class: "space-y-4",
                div { class: "h-5 bg-muted rounded w-24" }
                for i in 0..2 {
                    div {
                        key: "{i}",
                        class: "p-4 border border-border rounded-lg",
                        div { class: "h-4 bg-muted rounded w-1/4 mb-2" }
                        div { class: "h-3 bg-muted rounded w-3/4" }
                    }
                }
            }
        }
    }
}

/// Conflict detection banner for PRs.
#[component]
fn ConflictDetectionBanner(
    parent_commit: String,
    diff_content: String,
    repo: Option<Repository>,
) -> Element {
    let short_parent = truncate_commit(&parent_commit);
    let mut conflicts = use_signal(Vec::<ConflictInfo>::new);
    let mut checking = use_signal(|| false);
    let mut show_details = use_signal(|| false);
    let detect_gen = use_stale_guard();

    let repo_key = repo.as_ref().map(|r| r.naddr.clone()).unwrap_or_default();
    use_effect(use_reactive(
        (&diff_content, &parent_commit, &repo_key, &repo),
        move |(diff, parent, _repo_key, repo)| {
            let generation = detect_gen.bump();
            conflicts.set(Vec::new());
            checking.set(false);
            if diff.is_empty() {
                return;
            }
            if let Some(r) = repo.as_ref() {
                let r = r.clone();
                checking.set(true);
                spawn(async move {
                    let results = detect_conflicts(&r, &diff, &parent).await;
                    if detect_gen.current() != generation {
                        return;
                    }
                    conflicts.set(results);
                    checking.set(false);
                });
            }
        },
    ));

    let conflict_count = conflicts.read().len();
    let (banner_class, icon_class) = if conflict_count > 0 {
        (
            "p-3 rounded-lg border bg-amber-500/10 border-amber-500/20 text-sm",
            "w-4 h-4 text-amber-600 dark:text-amber-400 shrink-0 mt-0.5",
        )
    } else {
        (
            "p-3 rounded-lg border bg-blue-500/10 border-blue-500/20 text-sm",
            "w-4 h-4 text-blue-600 dark:text-blue-400 shrink-0 mt-0.5",
        )
    };

    rsx! {
        div { class: "{banner_class}",
            div { class: "flex items-start gap-2",
                crate::components::icons::InfoIcon { class: icon_class.to_string() }
                div { class: "flex-1",
                    p { class: if conflict_count > 0 { "text-amber-700 dark:text-amber-400" } else { "text-blue-700 dark:text-blue-400" },
                        "Based on commit "
                        code { class: "px-1 py-0.5 bg-blue-500/10 rounded text-xs font-mono", "{short_parent}" }
                        if checking() {
                            " — checking for conflicts..."
                        } else if conflict_count > 0 {
                            " — {conflict_count} potential conflict(s) detected"
                        }
                    }
                    if conflict_count > 0 && !checking() {
                        button {
                            r#type: "button",
                            class: "text-xs text-amber-700 dark:text-amber-400 mt-1 underline",
                            onclick: move |_| {
                                let current = *show_details.read();
                                show_details.set(!current);
                            },
                            if *show_details.read() { "Hide details" } else { "Show details" }
                        }
                        if *show_details.read() {
                            div { class: "mt-2 space-y-1",
                                for conflict in conflicts.read().iter() {
                                    {
                                        let (type_label, type_class) = match conflict.conflict_type {
                                            ConflictType::ContextMismatch => ("Changed", "text-amber-600 dark:text-amber-400"),
                                            ConflictType::FileDeleted => ("Deleted", "text-destructive"),
                                            ConflictType::FileAlreadyExists => ("Exists", "text-amber-600 dark:text-amber-400"),
                                        };
                                        rsx! {
                                            div {
                                                key: "{conflict.file_path}-{type_label}",
                                                class: "flex items-start gap-2 text-xs",
                                                span { class: "px-1.5 py-0.5 rounded bg-muted font-medium shrink-0 {type_class}",
                                                    "{type_label}"
                                                }
                                                div {
                                                    code { class: "font-mono text-muted-foreground", "{conflict.file_path}" }
                                                    p { class: "text-muted-foreground/70 mt-0.5", "{conflict.details}" }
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
    }
}
