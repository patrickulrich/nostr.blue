//! Discussion Detail Page
//!
//! View a single repository discussion (NIP-23 Kind 30023 / legacy 9805) with
//! WoT-grouped comments, `NoteFollowReportBanner`, `CodeModerationMenu`, and reactions.
use super::ViewerHeader;
use crate::components::code::{CodeCommentThread, CodeMarkdownBody, CodeModerationMenu};
use crate::components::{NoteFollowReportBanner, ReactionButton, UserAvatar, WotAuthorCue};
use crate::hooks::use_reaction;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::services::git_hosting::discussions::{
    fetch_discussion, fetch_discussion_comments_by_id, publish_discussion_comment_by_id,
};
use crate::services::git_hosting::fetch_repository;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::{auth_store, nostr_client};
use crate::utils::format_relative_time_or;
use crate::utils::nip34::{Discussion, Repository};
use dioxus::prelude::*;

#[component]
pub fn CodeDiscussionViewer(note_id: String) -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let mut discussion_result = use_signal(|| None::<Result<Discussion, String>>);
    let mut loading = use_signal(|| true);
    let mut reload_tick = use_signal(|| 0u32);
    let request_gen = use_stale_guard();
    let tick = *reload_tick.read();

    use_effect(use_reactive((&note_id, &tick), move |(note_id, _)| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let generation = request_gen.bump();
        discussion_result.set(None);
        spawn(async move {
            loading.set(true);
            let result = fetch_discussion(&note_id).await;
            if request_gen.current() != generation {
                return;
            }
            discussion_result.set(Some(result));
            loading.set(false);
        });
    }));

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            ViewerHeader {
                back_to: None,
                title: "Discussion".to_string(),
                title_icon: Some(rsx! {
                    crate::components::icons::CommentIcon { class: "w-5 h-5".to_string() }
                }),
            }
            div { class: "max-w-4xl mx-auto p-3 sm:p-4",
                if !*nostr_client::CLIENT_INITIALIZED.read()
                    || (*loading.read() && discussion_result.read().is_none())
                {
                    LoadingSkeleton {}
                } else {
                    match discussion_result.read().as_ref() {
                        Some(Ok(discussion)) => rsx! {
                            DiscussionContent {
                                discussion: discussion.clone(),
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

#[component]
fn DiscussionContent(
    discussion: Discussion,
    is_authenticated: bool,
    user_pubkey: String,
) -> Element {
    let discussion_id = discussion.event_id.clone();
    let discussion_pubkey = discussion.pubkey.clone();
    let repo_naddr = discussion.repository_naddr.clone();

    let pk_req = discussion.pubkey.clone();
    use_effect(use_reactive(&pk_req, move |pk| {
        crate::stores::profiles::queue_profile_request(pk);
    }));
    let author_profile = crate::stores::profiles::get_cached_profile_tracked(&discussion.pubkey);
    let author_name = author_profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .unwrap_or_else(|| discussion.pubkey_display());

    let mut repo_data = use_signal(|| None::<Repository>);
    let repo_gen = use_stale_guard();
    use_effect(use_reactive(&repo_naddr, move |naddr| {
        let generation = repo_gen.bump();
        repo_data.set(None);
        if naddr.is_empty() {
            return;
        }
        spawn(async move {
            if let Ok(repo) = fetch_repository(&naddr).await
                && repo_gen.current() == generation
            {
                repo_data.set(Some(repo));
            }
        });
    }));

    let has_signer = *HAS_SIGNER.read();
    let reaction = use_reaction(discussion.event_id.clone(), discussion.pubkey.clone(), None);
    let mut new_comment = use_signal(String::new);
    let mut is_submitting = use_signal(|| false);
    let mut comment_error = use_signal(|| None::<String>);
    let mut comments = use_resource(use_reactive(&discussion_id, move |id| async move {
        fetch_discussion_comments_by_id(&id).await
    }));

    let category_label = discussion.category.as_deref().map(|c| match c {
        "general" => "General",
        "ideas" => "Ideas",
        "q-a" => "Q&A",
        "show-and-tell" => "Show & Tell",
        other => other,
    });

    let handle_submit_comment = {
        let discussion_id = discussion_id.clone();
        let discussion_pubkey = discussion_pubkey.clone();
        move |_| {
            if *is_submitting.peek() {
                return;
            }
            let content = new_comment.read().clone();
            let id = discussion_id.clone();
            let author = discussion_pubkey.clone();
            if content.trim().is_empty() {
                return;
            }
            is_submitting.set(true);
            comment_error.set(None);
            spawn(async move {
                match publish_discussion_comment_by_id(&id, &author, &content).await {
                    Ok(_) => {
                        new_comment.set(String::new());
                        comments.restart();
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
            NoteFollowReportBanner { event_id: discussion.event_id.clone() }
            div { class: "space-y-3",
                div { class: "flex items-start justify-between gap-3 flex-wrap",
                    h1 { class: "text-xl font-semibold text-foreground",
                        if let Some(subject) = &discussion.subject {
                            "{subject}"
                        } else {
                            "Discussion #{discussion.event_id.chars().take(8).collect::<String>()}"
                        }
                    }
                    div { class: "flex items-center gap-2 shrink-0",
                        if let Some(cat) = category_label {
                            span { class: "px-2.5 py-0.5 text-xs rounded-full bg-primary/10 text-primary border border-primary/20",
                                "{cat}"
                            }
                        }
                        CodeModerationMenu {
                            event_id: discussion.event_id.clone(),
                            author_pubkey: discussion.pubkey.clone(),
                            is_own: user_pubkey.eq_ignore_ascii_case(&discussion.pubkey),
                        }
                    }
                }
                div { class: "flex items-center gap-2.5 flex-wrap",
                    Link {
                        to: Route::Profile {
                            pubkey: crate::utils::nips::nip19_urls::profile_route_id(&discussion.pubkey),
                        },
                        class: "flex items-center gap-2 hover:underline",
                        UserAvatar {
                            picture: author_profile.as_ref().and_then(|p| p.picture.clone()),
                            name: author_name.clone(),
                            class: "w-6 h-6 rounded-full shrink-0".to_string(),
                            author_pubkey: Some(discussion.pubkey.clone()),
                        }
                        span { class: "text-sm font-medium", "{author_name}" }
                    }
                    WotAuthorCue { author_pubkey: discussion.pubkey.clone() }
                    if let Some(repo) = repo_data.read().as_ref() {
                        if let Some(role) = crate::utils::permissions::user_role_label(&discussion.pubkey, repo) {
                            span {
                                class: if role == "Owner" {
                                    "px-1.5 py-0.5 text-xs rounded-full bg-purple-500/10 text-purple-600 dark:text-purple-400 border border-purple-500/20"
                                } else {
                                    "px-1.5 py-0.5 text-xs rounded-full bg-blue-500/10 text-blue-600 dark:text-blue-400 border border-blue-500/20"
                                },
                                "{role}"
                            }
                        }
                    }
                    span { class: "text-sm text-muted-foreground",
                        "started "
                        {format_relative_time_or(discussion.created_at, "Unknown")}
                    }
                }
            }

            div { class: "p-4 rounded-2xl border border-border/60 bg-card shadow-xs",
                CodeMarkdownBody { content: discussion.content.clone() }
            }

            ReactionButton { reaction: reaction.clone(), has_signer }

            div { class: "space-y-4",
                h3 { class: "font-semibold flex items-center gap-2",
                    "Comments"
                    span { class: "px-1.5 py-0.5 text-xs rounded-full bg-muted tabular-nums",
                        {match &*comments.read() {
                            Some(Ok(list)) => list.len().to_string(),
                            _ => discussion.comment_count.to_string(),
                        }}
                    }
                }
                match &*comments.read() {
                    Some(Ok(comment_list)) => rsx! {
                        CodeCommentThread {
                            comments: comment_list.clone(),
                            root_author_pubkey: discussion.pubkey.clone(),
                            repo: repo_data.read().clone(),
                            show_reactions: true,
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
                                    class: "p-3 border border-border rounded-xl animate-pulse",
                                    div { class: "h-4 bg-muted rounded w-1/4 mb-2" }
                                    div { class: "h-3 bg-muted rounded w-3/4" }
                                }
                            }
                        }
                    },
                }

                if is_authenticated && has_signer {
                    div { class: "border border-border rounded-xl overflow-hidden bg-card",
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
                                class: "px-3 py-1.5 text-sm bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition disabled:opacity-50 cursor-pointer",
                                disabled: *is_submitting.read() || new_comment.read().trim().is_empty(),
                                onclick: handle_submit_comment,
                                if *is_submitting.read() { "Submitting..." } else { "Comment" }
                            }
                        }
                    }
                } else if is_authenticated {
                    div { class: "p-4 bg-muted/60 rounded-xl text-center",
                        p { class: "text-sm text-muted-foreground", "Connect your signer to post comments" }
                    }
                } else {
                    div { class: "p-4 bg-muted/60 rounded-xl text-center",
                        p { class: "text-sm text-muted-foreground", "Sign in to leave a comment" }
                    }
                }
            }

            div { class: "pt-4 border-t border-border text-xs text-muted-foreground space-y-1",
                p { "Event ID: {discussion.event_id}" }
                if !discussion.repository_naddr.is_empty() {
                    p {
                        "Repository: "
                        Link {
                            to: Route::CodeRepo {
                                naddr: discussion.repository_naddr.clone(),
                            },
                            class: "text-primary hover:underline",
                            {repo_data.read().as_ref().map(|r| r.display_name().to_string()).unwrap_or_else(|| "View Repository".to_string())}
                        }
                    }
                }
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
            h3 { class: "font-semibold text-lg", "Discussion Not Found" }
            p { class: "text-muted-foreground text-sm", "{message}" }
            div { class: "flex items-center justify-center gap-2",
                button {
                    r#type: "button",
                    class: "px-4 py-2 text-sm font-medium rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                    onclick: move |e| on_retry.call(e),
                    "Retry"
                }
                Link {
                    to: Route::CodeHome {},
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
            div { class: "h-32 bg-muted rounded-xl" }
            div { class: "space-y-4",
                div { class: "h-5 bg-muted rounded w-24" }
                for i in 0..2 {
                    div {
                        key: "{i}",
                        class: "p-4 border border-border rounded-xl",
                        div { class: "h-4 bg-muted rounded w-1/4 mb-2" }
                        div { class: "h-3 bg-muted rounded w-3/4" }
                    }
                }
            }
        }
    }
}
