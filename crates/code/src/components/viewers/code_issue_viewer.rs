//! Issue Detail Page
//!
//! View a single NIP-34 Git issue (Kind 1621) with Markdown rendering, comments,
//! canonical folded bounties (create, claim, release), and permission-based status controls.
use crate::components::code::bounty_badge::BountyStatusBadge;
use crate::components::code::bounty_form::BountyForm;
use crate::components::code::status_badge::StatusDisplayContext;
use crate::components::code::{
    CodeCommentThread, CodeMarkdownBody, CodeModerationMenu, LabelPicker,
};
use crate::components::viewers::ViewerHeader;
use crate::components::{
    CodeStatusBadge, ConfirmModal, NoteFollowReportBanner, UserAvatar, WotAuthorCue,
};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::services::git_hosting::bounties::{
    cancel_bounty, claim_bounty, fetch_bounties_for_issue, mark_bounty_paid_after_ambiguous,
    release_bounty, reopen_ambiguous_bounty_to_claimed,
};
use crate::services::git_hosting::{
    fetch_comments_by_id, fetch_issue, fetch_repository, publish_comment_by_id,
    publish_label_overlay, update_issue_status_by_id,
};
use crate::services::payments::rails::lightning_dispatch;
use crate::stores::{auth_store, nostr_client};
use crate::utils::format::format_npub_short;
use crate::utils::format_relative_time_or;
use crate::utils::nip34::{Bounty, BountyStatus, Issue, IssueStatus, Repository};
use crate::utils::permissions;
use dioxus::prelude::*;

/// Issue detail page component
#[component]
pub fn CodeIssueViewer(note_id: String) -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let mut issue_result = use_signal(|| None::<Result<Issue, String>>);
    let mut loading = use_signal(|| true);
    let fetch_gen = use_stale_guard();
    let mut reload_tick = use_signal(|| 0u32);
    let tick = *reload_tick.read();
    use_effect(use_reactive((&note_id, &tick), move |(note_id, _)| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let generation = fetch_gen.bump();
        issue_result.set(None);
        loading.set(true);
        spawn(async move {
            let result = fetch_issue(&note_id).await;
            if fetch_gen.current() != generation {
                return;
            }
            issue_result.set(Some(result));
            loading.set(false);
        });
    }));
    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            ViewerHeader {
                back_to: Some(crate::route_paths::code_home().into()),
                title: "Issue".to_string(),
                title_icon: rsx! {
                    crate::components::icons::InfoCircleIcon { class: "w-5 h-5".to_string() }
                },
            }
            div { class: "max-w-5xl mx-auto p-3 sm:p-4",
                if !*nostr_client::CLIENT_INITIALIZED.read()
                    || (*loading.read() && issue_result.read().is_none())
                {
                    LoadingSkeleton {}
                } else {
                    match issue_result.read().as_ref() {
                        Some(Ok(issue)) => rsx! {
                            IssueContent {
                                issue: issue.clone(),
                                is_authenticated: auth.is_authenticated,
                                user_pubkey: auth.pubkey.clone().unwrap_or_default(),
                            }
                        },
                        Some(Err(e)) => rsx! {
                            ErrorState {
                                message: e.clone(),
                                on_retry: move |_| reload_tick.with_mut(|n| *n = n.wrapping_add(1)),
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BountyRecoveryAction {
    ConfirmPaid,
    ReopenClaimed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingBountyRecovery {
    bounty_eid: String,
    amount_sats: u64,
    claimer_pubkey: String,
    action: BountyRecoveryAction,
}

impl BountyRecoveryAction {
    fn modal_title(self) -> &'static str {
        match self {
            Self::ConfirmPaid => "Confirm Bounty Paid",
            Self::ReopenClaimed => "Reopen Bounty to Claimed",
        }
    }

    fn confirm_label(self) -> &'static str {
        match self {
            Self::ConfirmPaid => "Confirm Paid",
            Self::ReopenClaimed => "Reopen to Claimed",
        }
    }

    fn modal_message(self, amount_sats: u64) -> String {
        match self {
            Self::ConfirmPaid => format!(
                "Confirm that you verified the {amount_sats} sat payment settled in your wallet? This publishes a final Paid status to relays."
            ),
            Self::ReopenClaimed => format!(
                "Reopen this {amount_sats} sat bounty to Claimed? Only proceed after confirming in your wallet that no payment was sent. Once reopened, you can retry payment or cancel the bounty."
            ),
        }
    }
}

#[component]
fn IssueContent(issue: Issue, is_authenticated: bool, user_pubkey: String) -> Element {
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let can_write = is_authenticated && has_signer;
    let has_instant_wallet = lightning_dispatch::has_any_ready_instant_rail(true);

    let issue_id = issue.event_id.clone();
    let issue_pubkey = issue.pubkey.clone();
    let repo_naddr_for_bounty = issue.repository_naddr.clone();
    let mut display_status = use_signal(|| issue.status);
    use_effect(use_reactive(&issue.status, move |status| {
        display_status.set(status);
    }));
    let mut display_labels = use_signal(|| issue.labels.clone());
    use_effect(use_reactive(&issue.labels, move |labels| {
        display_labels.set(labels);
    }));
    let mut editing_labels = use_signal(|| false);
    let mut draft_labels = use_signal(|| issue.labels.clone());
    let mut label_error = use_signal(|| None::<String>);
    let mut is_saving_labels = use_signal(|| false);
    let mut pending_cancel_bounty = use_signal(|| None::<(String, u64)>);
    let mut is_cancelling_bounty = use_signal(|| false);
    let mut pending_recovery_bounty = use_signal(|| None::<PendingBountyRecovery>);
    let mut is_recovering_bounty = use_signal(|| false);

    let pk_for_req = issue.pubkey.clone();
    use_effect(use_reactive(&pk_for_req, move |pk| {
        crate::stores::profiles::queue_profile_request(pk);
    }));
    let author_profile = crate::stores::profiles::get_cached_profile_tracked(&issue.pubkey);
    let author_name = author_profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .unwrap_or_else(|| issue.pubkey_display());

    // Fetch repository for permission checks
    let mut repo = use_signal(|| None::<Repository>);
    let repo_gen = use_stale_guard();
    let repo_naddr = issue.repository_naddr.clone();
    use_effect(use_reactive(&repo_naddr, move |naddr| {
        repo.set(None);
        let generation = repo_gen.bump();
        if naddr.is_empty() {
            return;
        }
        spawn(async move {
            match fetch_repository(&naddr).await {
                Ok(r) => {
                    if repo_gen.current() == generation {
                        repo.set(Some(r));
                    }
                }
                Err(e) => {
                    log::warn!("Failed to fetch repository {naddr}: {e}");
                }
            }
        });
    }));

    // Fetch canonical folded bounties for this issue
    let mut bounties = use_signal(Vec::<Bounty>::new);
    let bounties_gen = use_stale_guard();
    let mut bounties_error = use_signal(|| None::<String>);
    let mut bounties_loading = use_signal(|| false);
    let mut show_bounty_form = use_signal(|| false);
    let issue_id_for_bounties = issue_id.clone();
    use_effect(use_reactive(&issue_id_for_bounties, move |id| {
        bounties.set(Vec::new());
        bounties_error.set(None);
        bounties_loading.set(true);
        show_bounty_form.set(false);
        pending_cancel_bounty.set(None);
        pending_recovery_bounty.set(None);
        let generation = bounties_gen.bump();
        spawn(async move {
            match fetch_bounties_for_issue(&id).await {
                Ok(b) => {
                    if bounties_gen.current() == generation {
                        bounties.set(b);
                        bounties_loading.set(false);
                    }
                }
                Err(e) => {
                    log::error!("Failed to fetch bounties: {e}");
                    if bounties_gen.current() == generation {
                        bounties_error.set(Some(format!("Failed to load bounties: {e}")));
                        bounties_loading.set(false);
                    }
                }
            }
        });
    }));

    let can_update_status = can_write
        && repo
            .read()
            .as_ref()
            .map(|r| permissions::can_change_status(&user_pubkey, r, &issue.pubkey))
            .unwrap_or(user_pubkey == issue.pubkey);

    let mut new_comment = use_signal(String::new);
    let mut is_submitting = use_signal(|| false);
    let mut comment_error = use_signal(|| None::<String>);
    let mut is_updating_status = use_signal(|| false);
    let mut status_error = use_signal(|| None::<String>);
    let mut claiming_bounty = use_signal(|| Option::<String>::None);
    let mut bounty_error = use_signal(|| Option::<String>::None);

    let comments_gen = use_stale_guard();
    let comments = use_resource(use_reactive(&issue_id, move |id| {
        let _ = comments_gen.track();
        async move { fetch_comments_by_id(&id).await }
    }));

    let handle_status_change = {
        let issue_id = issue_id.clone();
        move |new_status: IssueStatus| {
            if *is_updating_status.peek() {
                return;
            }
            is_updating_status.set(true);
            let id = issue_id.clone();
            spawn(async move {
                status_error.set(None);
                match update_issue_status_by_id(&id, new_status).await {
                    Ok(_) => {
                        display_status.set(new_status);
                    }
                    Err(e) => {
                        status_error.set(Some(format!("Failed to update status: {e}")));
                    }
                }
                is_updating_status.set(false);
            });
        }
    };

    let handle_submit_comment = {
        let issue_id = issue_id.clone();
        let issue_pubkey = issue_pubkey.clone();
        move |_| {
            if *is_submitting.peek() {
                return;
            }
            let content = new_comment.read().clone();
            let id = issue_id.clone();
            let issue_author = issue_pubkey.clone();
            if content.trim().is_empty() {
                return;
            }
            is_submitting.set(true);
            spawn(async move {
                comment_error.set(None);
                match publish_comment_by_id(&id, &issue_author, &content).await {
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

    rsx! {
        div { class: "space-y-6",
            NoteFollowReportBanner { event_id: issue.event_id.clone() }
            // Header section
            div { class: "space-y-3",
                div { class: "flex items-start justify-between gap-3 flex-wrap",
                    h1 { class: "text-xl font-semibold text-foreground", "{issue.display_title()}" }
                    div { class: "flex items-center gap-2 shrink-0",
                        {
                            #[cfg(feature = "ai_chat")]
                            {
                                let ai_title = issue.display_title();
                                let ai_body: String = issue.content.chars().take(4000).collect();
                                let ai_id = issue.event_id.clone();
                                let ai_labels = issue.labels.join(", ");
                                rsx! {
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1 px-2.5 py-1 text-xs font-medium rounded-lg bg-primary/10 text-primary hover:bg-primary/20 transition cursor-pointer",
                                        onclick: move |_| {
                                            nostrblue_core::lifecycle::open_quick_ai_payload(
                                                nostrblue_core::lifecycle::QuickAiPayload {
                                                    kind: nostrblue_core::lifecycle::AiContextKind::CodeIssue,
                                                    title: ai_title.clone(),
                                                    subtitle: (!ai_labels.is_empty()).then(|| format!("Labels: {ai_labels}")),
                                                    excerpt: ai_body.lines().take(3).collect::<Vec<_>>().join(" "),
                                                    system_context: format!(
                                                        "NIP-34 Git Issue ({ai_id}):\nTitle: {ai_title}\nLabels: {ai_labels}\n\n{ai_body}"
                                                    ),
                                                    source_path: Some(crate::route_paths::code_issue_detail(&(ai_id.clone()))),
                                                    suggested_prompts: vec![
                                                        nostrblue_core::lifecycle::AiQuickPrompt::new(
                                                            "Triage & root cause",
                                                            "Analyze this issue, identify likely root causes, and suggest reproduction steps.",
                                                        ),
                                                        nostrblue_core::lifecycle::AiQuickPrompt::new(
                                                            "Propose a fix",
                                                            "Outline a clean implementation plan and test cases to resolve this issue.",
                                                        ),
                                                    ],
                                                    auto_prompt: None,
                                                },
                                            );
                                        },
                                        crate::components::icons::SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                                        span { "Ask AI" }
                                    }
                                }
                            }
                            #[cfg(not(feature = "ai_chat"))]
                            {
                                rsx! {}
                            }
                        }
                        CodeStatusBadge {
                            status: display_status(),
                            context: StatusDisplayContext::Issue,
                        }
                        CodeModerationMenu {
                            event_id: issue.event_id.clone(),
                            author_pubkey: issue.pubkey.clone(),
                            is_own: user_pubkey.eq_ignore_ascii_case(&issue.pubkey),
                        }
                    }
                }
                div { class: "flex items-center gap-2.5 flex-wrap",
                    Link {
                        to: crate::route_paths::profile(&(crate::utils::nips::nip19_urls::profile_route_id(&issue.pubkey))),
                        class: "flex items-center gap-2 hover:underline",
                        UserAvatar {
                            picture: author_profile.as_ref().and_then(|p| p.picture.clone()),
                            name: author_name.clone(),
                            class: "w-6 h-6 rounded-full shrink-0".to_string(),
                            author_pubkey: Some(issue.pubkey.clone()),
                        }
                        span { class: "text-sm font-medium", "{author_name}" }
                    }
                    WotAuthorCue { author_pubkey: issue.pubkey.clone() }
                    span { class: "text-sm text-muted-foreground",
                        "opened "
                        {format_relative_time_or(issue.created_at, "Unknown")}
                    }
                }
            }

            // Status actions
            if can_update_status {
                if let Some(err) = status_error.read().as_ref() {
                    div { class: "p-3 bg-destructive/10 border border-destructive/20 rounded-lg text-destructive text-sm",
                        "{err}"
                    }
                }
                div { class: "flex flex-wrap gap-2",
                    if display_status() != IssueStatus::Closed {
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 text-sm bg-destructive/10 text-destructive rounded-lg hover:bg-destructive/20 transition disabled:opacity-50",
                            disabled: *is_updating_status.read(),
                            onclick: {
                                let mut handler = handle_status_change.clone();
                                move |_| handler(IssueStatus::Closed)
                            },
                            "Close Issue"
                        }
                    }
                    if display_status() == IssueStatus::Closed {
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 text-sm bg-emerald-500/10 text-emerald-600 dark:text-emerald-400 rounded-lg hover:bg-emerald-500/20 transition disabled:opacity-50",
                            disabled: *is_updating_status.read(),
                            onclick: {
                                let mut handler = handle_status_change.clone();
                                move |_| handler(IssueStatus::Open)
                            },
                            "Reopen Issue"
                        }
                    }
                }
            }

            // Two-column layout
            div { class: "grid grid-cols-1 lg:grid-cols-3 gap-6",
                // Left column (2/3) - main content
                div { class: "lg:col-span-2 space-y-6",
                    // Issue content card (rendered Markdown)
                    div { class: "p-4 border border-border rounded-xl bg-card",
                        CodeMarkdownBody { content: issue.content.clone() }
                    }

                    // Comments section
                    div { class: "space-y-4",
                        {
                            let displayed_comment_count = match comments.read().as_ref() {
                                Some(Ok(list)) => list.len(),
                                _ => issue.comment_count as usize,
                            };
                            rsx! {
                                h3 { class: "font-semibold flex items-center gap-2",
                                    "Comments"
                                    span { class: "px-1.5 py-0.5 text-xs rounded-full bg-muted", "{displayed_comment_count}" }
                                }
                            }
                        }
                        match &*comments.read() {
                            Some(Ok(comment_list)) => rsx! {
                                CodeCommentThread {
                                    comments: comment_list.clone(),
                                    root_author_pubkey: issue.pubkey.clone(),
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
                                    class: "w-full p-3 text-sm bg-background resize-none focus:outline-hidden",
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
                }

                // Right column (1/3) - sidebar
                div { class: "space-y-4",
                    // Bounty error
                    if let Some(err) = bounties_error.read().as_ref() {
                        div { class: "p-3 bg-destructive/10 border border-destructive/20 rounded-lg text-sm text-destructive",
                            "{err}"
                        }
                    }

                    // Bounties panel (with Add Bounty form wired)
                    div { class: "bg-card border border-border rounded-xl",
                        div { class: "px-4 py-3 border-b border-border bg-muted/30 flex items-center justify-between",
                            h3 { class: "font-semibold text-sm flex items-center gap-1.5",
                                crate::components::icons::BoltIcon { class: "w-4 h-4 text-amber-500".to_string() }
                                "Bounties"
                            }
                            if can_write && !*show_bounty_form.read() {
                                button {
                                    r#type: "button",
                                    class: "text-xs text-primary hover:underline font-medium",
                                    onclick: move |_| show_bounty_form.set(true),
                                    "+ Add Bounty"
                                }
                            }
                        }
                        div { class: "p-4 space-y-3",
                            if *show_bounty_form.read() {
                                BountyForm {
                                    issue_event_id: issue_id.clone(),
                                    repository_naddr: repo_naddr_for_bounty.clone(),
                                    on_cancel: move |_| show_bounty_form.set(false),
                                    on_created: {
                                        let issue_eid = issue_id.clone();
                                        move |_| {
                                            show_bounty_form.set(false);
                                            let gen_before = bounties_gen.current();
                                            let i = issue_eid.clone();
                                            spawn(async move {
                                                if let Ok(refreshed) = fetch_bounties_for_issue(&i).await
                                                    && bounties_gen.current() == gen_before
                                                {
                                                    bounties.set(refreshed);
                                                }
                                            });
                                        }
                                    },
                                }
                            }
                            if let Some(error) = bounty_error.read().as_ref() {
                                p { class: "text-xs text-destructive", "{error}" }
                            }
                            if *bounties_loading.read() && bounties.read().is_empty() {
                                div { class: "space-y-2 animate-pulse",
                                    div { class: "h-4 bg-muted rounded w-2/3" }
                                    div { class: "h-4 bg-muted rounded w-1/2" }
                                }
                            } else if bounties.read().is_empty() && !*show_bounty_form.read() {
                                p { class: "text-xs text-muted-foreground", "No bounties attached yet." }
                            } else {
                                for bounty in bounties.read().iter() {
                                    {
                                        let bounty_eid = bounty.root_event_id.clone();
                                        let bounty_amount = bounty.amount_sats;
                                        let bounty_status = bounty.status;
                                        let issue_eid = issue_id.clone();
                                        let is_bounty_owner = can_write
                                            && (user_pubkey.eq_ignore_ascii_case(&bounty.pubkey)
                                                || repo
                                                    .read()
                                                    .as_ref()
                                                    .map(|r| permissions::is_owner(&user_pubkey, r))
                                                    .unwrap_or(false));
                                        let claimer_label = bounty.claimer.as_ref().map(|pk| {
                                            crate::stores::profiles::get_cached_profile_tracked(pk)
                                                .and_then(|p| p.resolved_name())
                                                .unwrap_or_else(|| format_npub_short(pk))
                                        });
                                        rsx! {
                                            div {
                                                key: "{bounty.root_event_id}",
                                                class: "space-y-2 pb-2 border-b border-border/50 last:border-b-0 last:pb-0",
                                                div { class: "flex items-center justify-between gap-2",
                                                    BountyStatusBadge {
                                                        amount: bounty_amount,
                                                        status: bounty_status,
                                                    }
                                                }
                                                if let Some(ref c_label) = claimer_label {
                                                    p { class: "text-xs text-muted-foreground",
                                                        "Claimed by "
                                                        span { class: "font-medium text-foreground", "{c_label}" }
                                                    }
                                                }
                                                if can_write && bounty_status == BountyStatus::Pending {
                                                    button {
                                                        r#type: "button",
                                                        class: "w-full px-3 py-1.5 text-xs bg-blue-500/10 text-blue-600 dark:text-blue-400 border border-blue-500/20 rounded-lg hover:bg-blue-500/20 transition disabled:opacity-50",
                                                        disabled: claiming_bounty.read().is_some(),
                                                        onclick: {
                                                            let b_eid = bounty_eid.clone();
                                                            let i_eid = issue_eid.clone();
                                                            let b_amount = bounty_amount;
                                                            let repo_naddr = repo_naddr_for_bounty.clone();
                                                            move |_| {
                                                                if claiming_bounty.peek().is_some() {
                                                                    return;
                                                                }
                                                                bounty_error.set(None);
                                                                claiming_bounty.set(Some(b_eid.clone()));
                                                                let gen_before = bounties_gen.current();
                                                                let b = b_eid.clone();
                                                                let i = i_eid.clone();
                                                                let repo_naddr = repo_naddr.clone();
                                                                spawn(async move {
                                                                    let Ok(b_id) = nostr::event::EventId::from_hex(&b) else {
                                                                        bounty_error.set(Some("Invalid bounty event ID".to_string()));
                                                                        claiming_bounty.set(None);
                                                                        return;
                                                                    };
                                                                    let Ok(i_id) = nostr::event::EventId::from_hex(&i) else {
                                                                        bounty_error.set(Some("Invalid issue event ID".to_string()));
                                                                        claiming_bounty.set(None);
                                                                        return;
                                                                    };
                                                                    let repo_coord = crate::utils::nip34::decode_naddr(&repo_naddr).ok();
                                                                    if let Err(e) = claim_bounty(b_id, i_id, b_amount, repo_coord.as_ref()).await {
                                                                        bounty_error.set(Some(format!("Failed to claim bounty: {e}")));
                                                                    } else if let Ok(refreshed) = fetch_bounties_for_issue(&i).await
                                                                        && bounties_gen.current() == gen_before
                                                                    {
                                                                        bounties.set(refreshed);
                                                                    }
                                                                    claiming_bounty.set(None);
                                                                });
                                                            }
                                                        },
                                                        "Claim Bounty"
                                                    }
                                                }
                                                if is_bounty_owner && bounty_status == BountyStatus::Claimed {
                                                    button {
                                                        r#type: "button",
                                                        class: "w-full px-3 py-1.5 text-xs bg-emerald-500/10 text-emerald-700 dark:text-emerald-400 border border-emerald-500/20 rounded-lg hover:bg-emerald-500/20 transition disabled:opacity-50",
                                                        disabled: !has_instant_wallet || claiming_bounty.read().is_some(),
                                                        title: if !has_instant_wallet { "Configure Spark, NWC, Cashu, or WebLN in Payments Settings to pay bounties" } else { "Pay claimer via your preferred Lightning wallet" },
                                                        onclick: {
                                                            let b_eid = bounty_eid.clone();
                                                            let i_eid = issue_eid.clone();
                                                            let amount = bounty_amount;
                                                            let claimer = bounty.claimer.clone();
                                                            let repo_naddr = repo_naddr_for_bounty.clone();
                                                            move |_| {
                                                                if claiming_bounty.peek().is_some() {
                                                                    return;
                                                                }
                                                                bounty_error.set(None);
                                                                claiming_bounty.set(Some(b_eid.clone()));
                                                                let gen_before = bounties_gen.current();
                                                                let b = b_eid.clone();
                                                                let i = i_eid.clone();
                                                                let c = claimer.clone();
                                                                let repo_naddr = repo_naddr.clone();
                                                                spawn(async move {
                                                                    let Some(c) = c.filter(|s| !s.is_empty()) else {
                                                                        bounty_error.set(Some("Cannot release bounty: no claimer found".to_string()));
                                                                        claiming_bounty.set(None);
                                                                        return;
                                                                    };
                                                                    let Ok(b_id) = nostr::event::EventId::from_hex(&b) else {
                                                                        bounty_error.set(Some("Invalid bounty event ID".to_string()));
                                                                        claiming_bounty.set(None);
                                                                        return;
                                                                    };
                                                                    let Ok(i_id) = nostr::event::EventId::from_hex(&i) else {
                                                                        bounty_error.set(Some("Invalid issue event ID".to_string()));
                                                                        claiming_bounty.set(None);
                                                                        return;
                                                                    };
                                                                    let repo_coord = crate::utils::nip34::decode_naddr(&repo_naddr).ok();
                                                                    match release_bounty(b_id, i_id, &c, amount, repo_coord.as_ref()).await {
                                                                        Ok(_) => {
                                                                            if let Ok(refreshed) = fetch_bounties_for_issue(&i).await
                                                                                && bounties_gen.current() == gen_before
                                                                            {
                                                                                bounties.set(refreshed);
                                                                            }
                                                                        }
                                                                        Err(e) => {
                                                                            bounty_error.set(Some(format!("Failed to release bounty: {e}")));
                                                                            if let Ok(refreshed) = fetch_bounties_for_issue(&i).await
                                                                                && bounties_gen.current() == gen_before
                                                                            {
                                                                                bounties.set(refreshed);
                                                                            }
                                                                        }
                                                                    }
                                                                    claiming_bounty.set(None);
                                                                });
                                                            }
                                                        },
                                                        if !has_instant_wallet { "Connect Lightning Wallet to Release" } else { "Release Payment" }
                                                    }
                                                }
                                                if is_bounty_owner && bounty_status == BountyStatus::Paying {
                                                    div { class: "p-2.5 rounded-lg bg-amber-500/10 border border-amber-500/20 space-y-2",
                                                        p { class: "text-xs text-amber-700 dark:text-amber-300",
                                                            "Payment status is unconfirmed. Check your wallet history, then confirm as paid or reopen to retry or cancel."
                                                        }
                                                        if let Some(paying_claimer) = bounty.claimer.as_deref().filter(|s| !s.is_empty()) {
                                                            div { class: "flex flex-col gap-1.5",
                                                                button {
                                                                    r#type: "button",
                                                                    class: "w-full px-3 py-1.5 text-xs bg-emerald-500/10 text-emerald-700 dark:text-emerald-400 border border-emerald-500/20 rounded-lg hover:bg-emerald-500/20 transition disabled:opacity-50 cursor-pointer",
                                                                    disabled: *is_recovering_bounty.read() || *is_cancelling_bounty.read() || claiming_bounty.read().is_some(),
                                                                    onclick: {
                                                                        let b_eid = bounty_eid.clone();
                                                                        let amount = bounty_amount;
                                                                        let c_pk = paying_claimer.to_string();
                                                                        move |_| {
                                                                            bounty_error.set(None);
                                                                            pending_recovery_bounty.set(Some(PendingBountyRecovery {
                                                                                bounty_eid: b_eid.clone(),
                                                                                amount_sats: amount,
                                                                                claimer_pubkey: c_pk.clone(),
                                                                                action: BountyRecoveryAction::ConfirmPaid,
                                                                            }));
                                                                        }
                                                                    },
                                                                    "Confirm Paid"
                                                                }
                                                                button {
                                                                    r#type: "button",
                                                                    class: "w-full px-3 py-1.5 text-xs bg-amber-500/15 text-amber-800 dark:text-amber-300 border border-amber-500/30 rounded-lg hover:bg-amber-500/25 transition disabled:opacity-50 cursor-pointer",
                                                                    disabled: *is_recovering_bounty.read() || *is_cancelling_bounty.read() || claiming_bounty.read().is_some(),
                                                                    onclick: {
                                                                        let b_eid = bounty_eid.clone();
                                                                        let amount = bounty_amount;
                                                                        let c_pk = paying_claimer.to_string();
                                                                        move |_| {
                                                                            bounty_error.set(None);
                                                                            pending_recovery_bounty.set(Some(PendingBountyRecovery {
                                                                                bounty_eid: b_eid.clone(),
                                                                                amount_sats: amount,
                                                                                claimer_pubkey: c_pk.clone(),
                                                                                action: BountyRecoveryAction::ReopenClaimed,
                                                                            }));
                                                                        }
                                                                    },
                                                                    "Reopen to Claimed"
                                                                }
                                                            }
                                                        } else {
                                                            p { class: "text-xs text-muted-foreground",
                                                                "Missing claimer pubkey on Paying bounty event."
                                                            }
                                                        }
                                                    }
                                                }
                                                if is_bounty_owner
                                                    && matches!(
                                                        bounty_status,
                                                        BountyStatus::Pending | BountyStatus::Claimed
                                                    )
                                                {
                                                    button {
                                                        r#type: "button",
                                                        class: "w-full px-3 py-1.5 text-xs bg-destructive/10 text-destructive border border-destructive/20 rounded-lg hover:bg-destructive/20 transition disabled:opacity-50 cursor-pointer",
                                                        disabled: *is_cancelling_bounty.read() || claiming_bounty.read().is_some(),
                                                        onclick: {
                                                            let b_eid = bounty_eid.clone();
                                                            let amount = bounty_amount;
                                                            move |_| {
                                                                bounty_error.set(None);
                                                                pending_cancel_bounty.set(Some((b_eid.clone(), amount)));
                                                            }
                                                        },
                                                        if *is_cancelling_bounty.read() { "Cancelling..." } else { "Cancel Bounty" }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if let Some((b_eid, b_amount)) = pending_cancel_bounty.read().clone() {
                        ConfirmModal {
                            title: "Cancel Bounty".to_string(),
                            message: format!(
                                "Cancel this {b_amount} sat bounty? This publishes a cancelled status update to relays."
                            ),
                            confirm_text: Some("Cancel Bounty".to_string()),
                            cancel_text: Some("Keep Bounty".to_string()),
                            destructive: true,
                            busy: *is_cancelling_bounty.read(),
                            on_confirm: {
                                let i_hex = issue_id.clone();
                                let naddr = issue.repository_naddr.clone();
                                move |_| {
                                    if *is_cancelling_bounty.peek() {
                                        return;
                                    }
                                    is_cancelling_bounty.set(true);
                                    bounty_error.set(None);
                                    let bounty_hex = b_eid.clone();
                                    let i_hex = i_hex.clone();
                                    let naddr = naddr.clone();
                                    let gen_before = bounties_gen.current();
                                    spawn(async move {
                                        let res: Result<Vec<Bounty>, String> = async {
                                            let b_id = nostr::event::EventId::from_hex(&bounty_hex)
                                                .map_err(|e| format!("Invalid bounty ID: {e}"))?;
                                            let i_id = nostr::event::EventId::from_hex(&i_hex)
                                                .map_err(|e| format!("Invalid issue ID: {e}"))?;
                                            let repo_coord = crate::utils::nip34::decode_naddr(&naddr).ok();
                                            cancel_bounty(b_id, i_id, b_amount, repo_coord.as_ref()).await?;
                                            fetch_bounties_for_issue(&i_hex).await
                                        }
                                        .await;
                                        pending_cancel_bounty.set(None);
                                        match res {
                                            Ok(refreshed) => {
                                                if bounties_gen.current() == gen_before {
                                                    bounties.set(refreshed);
                                                }
                                                bounty_error.set(None);
                                            }
                                            Err(e) => {
                                                bounty_error.set(Some(format!("Failed to cancel bounty: {e}")));
                                            }
                                        }
                                        is_cancelling_bounty.set(false);
                                    });
                                }
                            },
                            on_cancel: move |_| {
                                if !*is_cancelling_bounty.peek() {
                                    pending_cancel_bounty.set(None);
                                }
                            },
                        }
                    }

                    if let Some(recovery) = pending_recovery_bounty.read().clone() {
                        ConfirmModal {
                            title: recovery.action.modal_title().to_string(),
                            message: recovery.action.modal_message(recovery.amount_sats),
                            confirm_text: Some(recovery.action.confirm_label().to_string()),
                            cancel_text: Some("Back".to_string()),
                            destructive: recovery.action == BountyRecoveryAction::ReopenClaimed,
                            busy: *is_recovering_bounty.read(),
                            on_confirm: {
                                let i_hex = issue_id.clone();
                                let naddr = issue.repository_naddr.clone();
                                move |_| {
                                    if *is_recovering_bounty.peek() {
                                        return;
                                    }
                                    is_recovering_bounty.set(true);
                                    bounty_error.set(None);
                                    let bounty_hex = recovery.bounty_eid.clone();
                                    let amount_sats = recovery.amount_sats;
                                    let claimer_pk = recovery.claimer_pubkey.clone();
                                    let action = recovery.action;
                                    let i_hex = i_hex.clone();
                                    let naddr = naddr.clone();
                                    let gen_before = bounties_gen.current();
                                    spawn(async move {
                                        let action_res: Result<nostr::event::EventId, String> = async {
                                            let b_id = nostr::event::EventId::from_hex(&bounty_hex)
                                                .map_err(|e| format!("Invalid bounty ID: {e}"))?;
                                            let i_id = nostr::event::EventId::from_hex(&i_hex)
                                                .map_err(|e| format!("Invalid issue ID: {e}"))?;
                                            let repo_coord = crate::utils::nip34::decode_naddr(&naddr).ok();
                                            match action {
                                                BountyRecoveryAction::ConfirmPaid => {
                                                    mark_bounty_paid_after_ambiguous(
                                                        b_id,
                                                        i_id,
                                                        &claimer_pk,
                                                        amount_sats,
                                                        repo_coord.as_ref(),
                                                    )
                                                    .await
                                                }
                                                BountyRecoveryAction::ReopenClaimed => {
                                                    reopen_ambiguous_bounty_to_claimed(
                                                        b_id,
                                                        i_id,
                                                        &claimer_pk,
                                                        amount_sats,
                                                        repo_coord.as_ref(),
                                                    )
                                                    .await
                                                }
                                            }
                                        }
                                        .await;
                                        if let Ok(refreshed) = fetch_bounties_for_issue(&i_hex).await
                                            && bounties_gen.current() == gen_before
                                        {
                                            bounties.set(refreshed);
                                        }
                                        pending_recovery_bounty.set(None);
                                        match action_res {
                                            Ok(_) => {
                                                bounty_error.set(None);
                                            }
                                            Err(e) => {
                                                let verb = match action {
                                                    BountyRecoveryAction::ConfirmPaid => "confirm bounty payment",
                                                    BountyRecoveryAction::ReopenClaimed => "reopen bounty",
                                                };
                                                bounty_error.set(Some(format!("Failed to {verb}: {e}")));
                                            }
                                        }
                                        is_recovering_bounty.set(false);
                                    });
                                }
                            },
                            on_cancel: move |_| {
                                if !*is_recovering_bounty.peek() {
                                    pending_recovery_bounty.set(None);
                                }
                            },
                        }
                    }

                    // Labels section
                    if !display_labels.read().is_empty() || can_update_status {
                        div { class: "bg-card border border-border rounded-xl",
                            div { class: "px-4 py-3 border-b border-border bg-muted/30 flex items-center justify-between gap-2",
                                h3 { class: "font-semibold text-sm", "Labels" }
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
                            div { class: "p-4 space-y-3",
                                if *editing_labels.read() {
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
                                                let i_id = issue_id.clone();
                                                let naddr = issue.repository_naddr.clone();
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
                                                    let i_id = i_id.clone();
                                                    let naddr = naddr.clone();
                                                    spawn(async move {
                                                        let res: Result<(), String> = async {
                                                            let target_eid = nostr::event::EventId::from_hex(&i_id)
                                                                .map_err(|e| format!("Invalid issue ID: {e}"))?;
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
                                } else if display_labels.read().is_empty() {
                                    p { class: "text-xs text-muted-foreground", "No labels yet." }
                                } else {
                                    div { class: "flex flex-wrap gap-2",
                                        for label in display_labels.read().iter() {
                                            span {
                                                key: "{label}",
                                                class: "px-2 py-0.5 text-xs rounded-full bg-blue-500/10 text-blue-600 dark:text-blue-400 border border-blue-500/20",
                                                "{label}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Repository link
                    if !issue.repository_naddr.is_empty() {
                        div { class: "bg-card border border-border rounded-xl p-3",
                            h4 { class: "text-xs font-medium text-muted-foreground mb-2", "Repository" }
                            Link {
                                to: crate::route_paths::code_repo(&(issue.repository_naddr.clone())),
                                class: "text-sm text-primary hover:underline",
                                {repo.read().as_ref().map(|r| r.display_name().to_string()).unwrap_or_else(|| "View Repository".to_string())}
                            }
                        }
                    }
                }
            }

            // Footer
            div { class: "pt-4 border-t border-border text-xs text-muted-foreground space-y-1",
                p { "Event ID: {issue.event_id}" }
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
            h3 { class: "font-semibold text-lg", "Issue Not Found" }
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
            div { class: "h-32 bg-muted rounded-lg" }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bounty_recovery_action_copy_and_amounts() {
        assert_eq!(BountyRecoveryAction::ConfirmPaid.confirm_label(), "Confirm Paid");
        assert!(BountyRecoveryAction::ConfirmPaid
            .modal_message(5000)
            .contains("5000 sat"));
        assert_eq!(
            BountyRecoveryAction::ReopenClaimed.confirm_label(),
            "Reopen to Claimed"
        );
        assert!(BountyRecoveryAction::ReopenClaimed
            .modal_message(2500)
            .contains("2500 sat"));
    }
}
