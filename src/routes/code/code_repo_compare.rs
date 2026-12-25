//! Repository Compare View
//!
//! Compare two branches or refs and view unified/side-by-side diff with branch dropdowns
//! hydrated from NIP-34 RepoState (30618) + forge REST fast-path.
use crate::components::code::{CodeRepoShell, DiffViewer};
use crate::components::icons;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::services::git_hosting::{
    fetch_repo_state, fetch_repository, file_fetcher, git_service,
};
use crate::stores::{auth_store, nostr_client};
use crate::utils::nip34::{decode_naddr, Repository};
use dioxus::prelude::*;

#[component]
pub fn CodeRepoCompare(naddr: String) -> Element {
    let mut base_branch = use_signal(|| "main".to_string());
    let mut head_branch = use_signal(String::new);
    let mut available_refs = use_signal(Vec::<String>::new);
    let mut diff_content = use_signal(String::new);
    let mut loading = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut has_compared = use_signal(|| false);
    let mut repo_result = use_signal(|| None::<Result<Repository, String>>);
    let request_gen = use_stale_guard();
    let compare_gen = use_stale_guard();

    use_effect(use_reactive(&naddr, move |naddr| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let generation = request_gen.bump();
        compare_gen.bump();
        repo_result.set(None);
        available_refs.set(Vec::new());
        diff_content.set(String::new());
        has_compared.set(false);
        error.set(None);
        loading.set(false);
        head_branch.set(String::new());
        spawn(async move {
            let result = fetch_repository(&naddr).await;
            if request_gen.current() != generation {
                return;
            }
            if let Ok(ref repo) = result {
                let mut refs: Vec<String> = Vec::new();
                if let Ok(coord) = decode_naddr(&repo.naddr)
                    && let Ok(Some(state)) = fetch_repo_state(&coord, &repo.relays).await
                {
                    if let Some(ref head) = state.head_branch {
                        base_branch.set(head.clone());
                    }
                    refs.extend(state.ordered_branches());
                }
                if refs.is_empty()
                    && let Ok(rest_branches) = file_fetcher::fetch_branches_rest(repo).await
                {
                    refs = rest_branches;
                }
                if refs.is_empty()
                    && (git_service::GitService::is_initialized()
                        || git_service::GitService::init().await.is_ok())
                    && let Ok(git_branches) = git_service().get_branches(repo).await
                {
                    refs = git_branches;
                }
                if request_gen.current() == generation && !refs.is_empty() {
                    if !refs.contains(&base_branch.peek().clone())
                        && let Some(first) = refs.first()
                    {
                        base_branch.set(first.clone());
                    }
                    if head_branch.peek().is_empty() && refs.len() >= 2 {
                        let base_now = base_branch.peek().clone();
                        if let Some(second) = refs.iter().find(|r| **r != base_now) {
                            head_branch.set(second.clone());
                        }
                    }
                    available_refs.set(refs);
                }
            }
            if request_gen.current() == generation {
                repo_result.set(Some(result));
            }
        });
    }));

    let handle_compare = move |_| {
        let base = base_branch.read().trim().to_string();
        let head = head_branch.read().trim().to_string();
        if base.is_empty() || head.is_empty() {
            error.set(Some(
                "Please specify both base and head branches or refs".to_string(),
            ));
            return;
        }
        let repo = match &*repo_result.read() {
            Some(Ok(r)) => r.clone(),
            Some(Err(e)) => {
                error.set(Some(format!("Repository error: {e}")));
                return;
            }
            None => {
                error.set(Some("Repository not loaded yet".to_string()));
                return;
            }
        };
        diff_content.set(String::new());
        loading.set(true);
        error.set(None);
        has_compared.set(true);
        let generation = compare_gen.bump();
        spawn(async move {
            // `compare_refs` tries GitHub REST API fast-path BEFORE cloning
            let res = git_service::git_service()
                .compare_refs(&repo, &base, &head)
                .await;
            if compare_gen.current() != generation {
                return;
            }
            match res {
                Ok(diff) => diff_content.set(diff),
                Err(e) => {
                    error.set(Some(e));
                    diff_content.set(String::new());
                }
            }
            loading.set(false);
        });
    };

    let repo_snapshot = repo_result
        .read()
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .cloned();
    let repo_name = repo_snapshot
        .as_ref()
        .map(|r| r.display_name().to_string())
        .unwrap_or_else(|| "Repository".to_string());
    let is_owner = repo_snapshot.as_ref().is_some_and(|r| {
        auth_store::AUTH_STATE
            .read()
            .pubkey
            .as_deref()
            .is_some_and(|pk| pk.eq_ignore_ascii_case(&r.pubkey))
    });

    let ai_btn = {
        #[cfg(feature = "ai_chat")]
        {
            if !diff_content.read().is_empty() {
                let b = base_branch.read().clone();
                let h = head_branch.read().clone();
                let d: String = diff_content.read().chars().take(4000).collect();
                let n = naddr.clone();
                Some(rsx! {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-2.5 py-1.5 text-xs font-medium rounded-lg bg-primary/10 text-primary hover:bg-primary/20 transition cursor-pointer",
                        onclick: move |_| {
                            crate::stores::ui::ai_chat_seed_store::open_quick_ai(
                                crate::stores::ui::ai_chat_seed_store::AiContextPayload {
                                    kind: crate::stores::ui::ai_chat_seed_store::AiContextKind::CodePullRequest,
                                    title: format!("Compare {b}...{h}"),
                                    subtitle: Some(format!("Branch diff ({b} → {h})")),
                                    excerpt: format!("Comparing {b} to {h}"),
                                    system_context: format!(
                                        "Git branch diff `{b}...{h}`:\n\n```diff\n{d}\n```"
                                    ),
                                    source_route: Some(Route::CodeRepoCompare { naddr: n.clone() }),
                                    suggested_prompts: vec![
                                        crate::stores::ui::ai_chat_seed_store::AiQuickPrompt::new(
                                            "Summarize changes",
                                            "Summarize the key changes between these two branches.",
                                        ),
                                        crate::stores::ui::ai_chat_seed_store::AiQuickPrompt::new(
                                            "Draft PR description",
                                            "Write a clear pull request title and summary for this diff.",
                                        ),
                                    ],
                                    auto_prompt: None,
                                },
                            );
                        },
                        icons::SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                        span { "Ask AI" }
                    }
                })
            } else {
                None
            }
        }
        #[cfg(not(feature = "ai_chat"))]
        {
            None::<Element>
        }
    };

    let refs_list = available_refs.read().clone();

    rsx! {
        CodeRepoShell {
            naddr: naddr.clone(),
            title: "Compare".to_string(),
            subtitle: Some(repo_name),
            title_icon: Some(rsx! { icons::GitCompareIcon { class: "w-5 h-5".to_string() } }),
            active_tab: Some("commits".to_string()),
            is_owner,
            trailing: ai_btn,
            div { class: "space-y-5",
                div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4 sm:p-5 space-y-4",
                    h2 { class: "text-base font-semibold text-foreground", "Compare Branches or Refs" }
                    div { class: "flex flex-col sm:flex-row items-stretch sm:items-end gap-3",
                        div { class: "flex-1 space-y-1.5",
                            label { class: "block text-xs font-medium text-muted-foreground", "Base" }
                            if !refs_list.is_empty() {
                                select {
                                    class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-foreground text-sm font-mono",
                                    value: "{base_branch}",
                                    onchange: move |e| base_branch.set(e.value()),
                                    for r in refs_list.iter() {
                                        option { key: "base-{r}", value: "{r}", "{r}" }
                                    }
                                }
                            } else {
                                input {
                                    class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-foreground placeholder:text-muted-foreground text-sm font-mono",
                                    r#type: "text",
                                    placeholder: "main",
                                    value: "{base_branch}",
                                    oninput: move |e| base_branch.set(e.value()),
                                }
                            }
                        }
                        span { class: "text-muted-foreground text-sm self-center hidden sm:block pb-2 font-mono", "..." }
                        div { class: "flex-1 space-y-1.5",
                            label { class: "block text-xs font-medium text-muted-foreground", "Head" }
                            if !refs_list.is_empty() {
                                select {
                                    class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-foreground text-sm font-mono",
                                    value: "{head_branch}",
                                    onchange: move |e| head_branch.set(e.value()),
                                    option { value: "", "Select branch..." }
                                    for r in refs_list.iter() {
                                        option { key: "head-{r}", value: "{r}", "{r}" }
                                    }
                                }
                            } else {
                                input {
                                    class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-foreground placeholder:text-muted-foreground text-sm font-mono",
                                    r#type: "text",
                                    placeholder: "feature/branch",
                                    value: "{head_branch}",
                                    oninput: move |e| head_branch.set(e.value()),
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl text-sm font-medium hover:bg-primary/90 transition disabled:opacity-50 cursor-pointer",
                            disabled: *loading.read(),
                            onclick: handle_compare,
                            if *loading.read() { "Comparing..." } else { "Compare" }
                        }
                    }
                    if let Some(err) = error.read().as_ref() {
                        div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/20 text-sm text-destructive",
                            "{err}"
                        }
                    }
                }
                if *loading.read() {
                    div { class: "text-center py-10",
                        icons::SpinnerIcon { class: "w-7 h-7 animate-spin text-primary mx-auto".to_string() }
                        p { class: "text-sm text-muted-foreground mt-3", "Computing diff..." }
                    }
                } else if *has_compared.read() && !diff_content.read().is_empty() {
                    DiffViewer { content: diff_content.read().clone(), is_cover_letter: false }
                    div { class: "flex justify-end",
                        Link {
                            to: Route::CodePullNew { naddr: naddr.clone() },
                            class: "px-4 py-2 text-sm font-medium bg-primary text-primary-foreground rounded-xl hover:bg-primary/90 transition",
                            "Create Pull Request"
                        }
                    }
                } else if *has_compared.read() && diff_content.read().is_empty() && error.read().is_none() {
                    div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center text-sm text-muted-foreground",
                        "No differences found — refs are identical."
                    }
                } else if !*has_compared.read() {
                    div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center text-sm text-muted-foreground",
                        "Choose a base and head branch to preview the diff."
                    }
                }
            }
        }
    }
}
