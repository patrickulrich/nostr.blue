//! Code Search Page
//!
//! Search repositories, issues, PRs, and code snippets inside `CodeHubShell`
//! with structured query syntax (`is:`, `label:`, `type:`, `author:`),
//! `WotTogglePill`, and mute/block filtering.
use crate::components::code::{CodeHubShell, CodeHubTab};
use crate::components::{icons, CodeIssueRow, CodePullRow, CodeRepoCard, CodeSnippetCard};
use crate::hooks::{use_mute_block_cache, use_stale_guard};
use crate::routes::Route;
use crate::services::git_hosting::{
    search_issues, search_prs, search_repositories, search_snippets,
};
use crate::stores::nostr_client;
use crate::stores::social::wot_store;
use crate::utils::format::format_npub_short;
use crate::utils::nip34::{DisplaySnippet, Issue, IssueStatus, PullRequest, Repository};
use dioxus::prelude::*;
use nostr::key::PublicKey;

#[derive(Clone, Debug, Default)]
struct ParsedQuery {
    text: String,
    status: Option<IssueStatus>,
    labels: Vec<String>,
    entity_type: Option<String>,
    author: Option<String>,
}

impl ParsedQuery {
    fn parse(input: &str) -> Self {
        let mut text_parts = Vec::new();
        let mut query = ParsedQuery::default();

        for token in input.split_whitespace() {
            if let Some(value) = token.strip_prefix("is:") {
                match value.to_lowercase().as_str() {
                    "open" => query.status = Some(IssueStatus::Open),
                    "closed" => query.status = Some(IssueStatus::Closed),
                    "merged" | "applied" => query.status = Some(IssueStatus::Applied),
                    "draft" => query.status = Some(IssueStatus::Draft),
                    _ => text_parts.push(token.to_string()),
                }
            } else if let Some(value) = token.strip_prefix("label:") {
                let normalized = value.to_lowercase();
                if !normalized.is_empty() && !query.labels.contains(&normalized) {
                    query.labels.push(normalized);
                }
            } else if let Some(value) = token.strip_prefix("type:") {
                match value.to_lowercase().as_str() {
                    "issue" | "issues" => query.entity_type = Some("issue".to_string()),
                    "pr" | "pull" | "prs" => query.entity_type = Some("pr".to_string()),
                    "repo" | "repository" | "repos" => query.entity_type = Some("repo".to_string()),
                    "snippet" | "snippets" | "code" => {
                        query.entity_type = Some("snippet".to_string())
                    }
                    _ => text_parts.push(token.to_string()),
                }
            } else if let Some(value) = token.strip_prefix("author:") {
                if !value.is_empty() {
                    let normalized = PublicKey::parse(value)
                        .map(|pk| pk.to_hex())
                        .unwrap_or_else(|_| value.to_string());
                    query.author = Some(normalized);
                }
            } else {
                text_parts.push(token.to_string());
            }
        }

        query.text = text_parts.join(" ");
        query
    }

    fn has_filters(&self) -> bool {
        self.status.is_some()
            || !self.labels.is_empty()
            || self.entity_type.is_some()
            || self.author.is_some()
    }

    fn matches_issue(&self, issue: &Issue) -> bool {
        if let Some(ref status) = self.status
            && issue.status != *status
        {
            return false;
        }
        if !self.labels.is_empty()
            && !self
                .labels
                .iter()
                .all(|l| issue.labels.iter().any(|il| il.eq_ignore_ascii_case(l)))
        {
            return false;
        }
        if let Some(ref author) = self.author
            && issue.pubkey != *author
        {
            return false;
        }
        true
    }

    fn matches_pr(&self, pr: &PullRequest) -> bool {
        if let Some(ref status) = self.status
            && pr.status != *status
        {
            return false;
        }
        if !self.labels.is_empty()
            && !self
                .labels
                .iter()
                .all(|l| pr.labels.iter().any(|il| il.eq_ignore_ascii_case(l)))
        {
            return false;
        }
        if let Some(ref author) = self.author
            && pr.pubkey != *author
        {
            return false;
        }
        true
    }

    fn matches_repo(&self, repo: &Repository) -> bool {
        if let Some(ref author) = self.author
            && repo.pubkey != *author
        {
            return false;
        }
        self.labels.is_empty()
            || self
                .labels
                .iter()
                .all(|l| repo.topics.iter().any(|t| t.eq_ignore_ascii_case(l)))
    }

    fn matches_snippet(&self, snippet: &DisplaySnippet) -> bool {
        if let Some(ref author) = self.author
            && snippet.pubkey != *author
        {
            return false;
        }
        true
    }

    fn show_repos(&self) -> bool {
        self.entity_type.is_none() || self.entity_type.as_deref() == Some("repo")
    }

    fn show_snippets(&self) -> bool {
        self.entity_type.is_none() || self.entity_type.as_deref() == Some("snippet")
    }

    fn show_issues(&self) -> bool {
        self.entity_type.is_none() || self.entity_type.as_deref() == Some("issue")
    }

    fn show_prs(&self) -> bool {
        self.entity_type.is_none() || self.entity_type.as_deref() == Some("pr")
    }
}

#[derive(Clone, Copy, PartialEq)]
enum SearchFilter {
    All,
    Repositories,
    Snippets,
    Issues,
    PullRequests,
}

#[component]
pub fn CodeSearch(q: String) -> Element {
    let query = q.clone();
    let mut search_input = use_signal(|| q.clone());
    let mut wot_only = use_signal(|| false);
    let (_, cached_blocked_users, _) = use_mute_block_cache();
    let q_for_sync = q.clone();
    use_effect(use_reactive(&q_for_sync, move |q_val| {
        search_input.set(q_val);
    }));
    let mut active_filter = use_signal(|| SearchFilter::All);
    let nav = use_navigator();
    let mut repos = use_signal(|| None::<Result<Vec<Repository>, String>>);
    let mut snippets = use_signal(|| None::<Result<Vec<DisplaySnippet>, String>>);
    let mut issues = use_signal(|| None::<Result<Vec<Issue>, String>>);
    let mut prs = use_signal(|| None::<Result<Vec<PullRequest>, String>>);
    let parsed = ParsedQuery::parse(&query);
    let parsed_for_filter = parsed.clone();
    let query_for_effect = query.clone();
    let request_gen = use_stale_guard();

    use_effect(use_reactive(&query_for_effect, move |q| {
        let parsed = ParsedQuery::parse(&q);
        let search_text: Option<String> = if parsed.text.is_empty() {
            None
        } else {
            Some(parsed.text.clone())
        };
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let generation = request_gen.bump();
        if q.trim().is_empty() {
            repos.set(Some(Ok(vec![])));
            snippets.set(Some(Ok(vec![])));
            issues.set(Some(Ok(vec![])));
            prs.set(Some(Ok(vec![])));
            return;
        }
        repos.set(if parsed.show_repos() { None } else { Some(Ok(vec![])) });
        snippets.set(if parsed.show_snippets() { None } else { Some(Ok(vec![])) });
        issues.set(if parsed.show_issues() { None } else { Some(Ok(vec![])) });
        prs.set(if parsed.show_prs() { None } else { Some(Ok(vec![])) });
        spawn(async move {
            let (repos_res, snippets_res, issues_res, prs_res) = futures::join!(
                async {
                    if parsed.show_repos() {
                        Some(search_repositories(search_text.as_deref(), 25).await)
                    } else {
                        None
                    }
                },
                async {
                    if parsed.show_snippets() {
                        Some(search_snippets(search_text.as_deref(), 25).await)
                    } else {
                        None
                    }
                },
                async {
                    if parsed.show_issues() {
                        Some(search_issues(search_text.as_deref(), 25).await)
                    } else {
                        None
                    }
                },
                async {
                    if parsed.show_prs() {
                        Some(search_prs(search_text.as_deref(), 25).await)
                    } else {
                        None
                    }
                }
            );
            if request_gen.current() != generation {
                return;
            }
            repos.set(Some(repos_res.unwrap_or(Ok(vec![])).map(|list| {
                list.into_iter().filter(|r| parsed.matches_repo(r)).collect()
            })));
            snippets.set(Some(snippets_res.unwrap_or(Ok(vec![])).map(|list| {
                list.into_iter()
                    .filter(|s| parsed.matches_snippet(s))
                    .collect()
            })));
            issues.set(Some(issues_res.unwrap_or(Ok(vec![])).map(|list| {
                list.into_iter()
                    .filter(|i| parsed.matches_issue(i))
                    .collect()
            })));
            prs.set(Some(prs_res.unwrap_or(Ok(vec![])).map(|list| {
                list.into_iter().filter(|p| parsed.matches_pr(p)).collect()
            })));
        });
    }));

    let wot_active = *wot_only.read();
    let blocked = cached_blocked_users.read().clone();
    let allow_author = |pk: &str| -> bool {
        if let Some(ref set) = blocked
            && set.contains(pk)
        {
            return false;
        }
        !(wot_active && wot_store::is_wot_active() && !wot_store::is_known_or_trusted(pk))
    };

    let visible_repos: Vec<Repository> = repos
        .read()
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .map(|v| v.iter().filter(|r| allow_author(&r.pubkey)).cloned().collect())
        .unwrap_or_default();
    let visible_snippets: Vec<DisplaySnippet> = snippets
        .read()
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .map(|v| v.iter().filter(|s| allow_author(&s.pubkey)).cloned().collect())
        .unwrap_or_default();
    let visible_issues: Vec<Issue> = issues
        .read()
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .map(|v| v.iter().filter(|i| allow_author(&i.pubkey)).cloned().collect())
        .unwrap_or_default();
    let visible_prs: Vec<PullRequest> = prs
        .read()
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .map(|v| v.iter().filter(|p| allow_author(&p.pubkey)).cloned().collect())
        .unwrap_or_default();

    let repo_count = visible_repos.len();
    let snippet_count = visible_snippets.len();
    let issue_count = visible_issues.len();
    let pr_count = visible_prs.len();
    let total_count = repo_count + snippet_count + issue_count + pr_count;
    let raw_total = repos.read().as_ref().and_then(|r| r.as_ref().ok()).map(|v| v.len()).unwrap_or(0)
        + snippets.read().as_ref().and_then(|r| r.as_ref().ok()).map(|v| v.len()).unwrap_or(0)
        + issues.read().as_ref().and_then(|r| r.as_ref().ok()).map(|v| v.len()).unwrap_or(0)
        + prs.read().as_ref().and_then(|r| r.as_ref().ok()).map(|v| v.len()).unwrap_or(0);

    rsx! {
        CodeHubShell {
            active_tab: CodeHubTab::Search,
            wot_only: Some(wot_active),
            on_toggle_wot: Some(EventHandler::new(move |_| {
                wot_only.with_mut(|v| *v = !*v);
            })),
            initial_search: q.clone(),
            div { class: "space-y-5",
                form {
                    class: "flex gap-2",
                    onsubmit: move |e| {
                        e.prevent_default();
                        let new_query = search_input.read().trim().to_string();
                        if !new_query.is_empty() {
                            nav.push(Route::CodeSearch { q: new_query });
                        }
                    },
                    div { class: "flex-1 relative",
                        input {
                            class: "w-full pl-10 pr-4 py-2.5 bg-card border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary",
                            r#type: "search",
                            placeholder: "Search... (try is:open label:bug type:issue)",
                            value: "{search_input}",
                            oninput: move |e| search_input.set(e.value()),
                        }
                        div { class: "absolute left-3 top-1/2 -translate-y-1/2 text-muted-foreground pointer-events-none",
                            icons::MagnifierAltIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                    button {
                        r#type: "submit",
                        class: "px-4 py-2.5 bg-primary text-primary-foreground rounded-xl text-sm font-medium hover:bg-primary/90 transition cursor-pointer",
                        "Search"
                    }
                }

                if !query.trim().is_empty() {
                    div { class: "flex items-center justify-between flex-wrap gap-2",
                        p { class: "text-xs font-medium text-muted-foreground",
                            "{total_count} result(s) for \"{query}\""
                        }
                        if parsed_for_filter.has_filters() {
                            div { class: "flex flex-wrap gap-1.5",
                                if let Some(ref status) = parsed_for_filter.status {
                                    span { class: "px-2 py-0.5 rounded-full text-xs bg-blue-500/10 text-blue-600 dark:text-blue-400 border border-blue-500/20",
                                        "is:{status.label().to_lowercase()}"
                                    }
                                }
                                for label in parsed_for_filter.labels.iter() {
                                    span {
                                        key: "{label}",
                                        class: "px-2 py-0.5 rounded-full text-xs bg-purple-500/10 text-purple-600 dark:text-purple-400 border border-purple-500/20",
                                        "label:{label}"
                                    }
                                }
                                if let Some(ref entity_type) = parsed_for_filter.entity_type {
                                    span { class: "px-2 py-0.5 rounded-full text-xs bg-emerald-500/10 text-emerald-700 dark:text-emerald-400 border border-emerald-500/20",
                                        "type:{entity_type}"
                                    }
                                }
                                if let Some(ref author) = parsed_for_filter.author {
                                    span { class: "px-2 py-0.5 rounded-full text-xs bg-amber-500/10 text-amber-700 dark:text-amber-400 border border-amber-500/20",
                                        "author:{format_npub_short(author)}"
                                    }
                                }
                            }
                        }
                    }
                }

                div { class: "flex gap-1.5 overflow-x-auto scrollbar-hide pb-1",
                    FilterChip {
                        label: "All",
                        count: total_count,
                        active: *active_filter.read() == SearchFilter::All,
                        onclick: move |_| active_filter.set(SearchFilter::All),
                    }
                    FilterChip {
                        label: "Repositories",
                        count: repo_count,
                        active: *active_filter.read() == SearchFilter::Repositories,
                        onclick: move |_| active_filter.set(SearchFilter::Repositories),
                    }
                    FilterChip {
                        label: "Snippets",
                        count: snippet_count,
                        active: *active_filter.read() == SearchFilter::Snippets,
                        onclick: move |_| active_filter.set(SearchFilter::Snippets),
                    }
                    FilterChip {
                        label: "Issues",
                        count: issue_count,
                        active: *active_filter.read() == SearchFilter::Issues,
                        onclick: move |_| active_filter.set(SearchFilter::Issues),
                    }
                    FilterChip {
                        label: "PRs",
                        count: pr_count,
                        active: *active_filter.read() == SearchFilter::PullRequests,
                        onclick: move |_| active_filter.set(SearchFilter::PullRequests),
                    }
                }

                if query.trim().is_empty() {
                    EmptySearch {}
                } else {
                    {
                        let filter = *active_filter.read();
                        let show_repos_sec = (filter == SearchFilter::All
                            || filter == SearchFilter::Repositories)
                            && parsed_for_filter.show_repos();
                        let show_snippets_sec = (filter == SearchFilter::All
                            || filter == SearchFilter::Snippets)
                            && parsed_for_filter.show_snippets();
                        let show_issues_sec = (filter == SearchFilter::All
                            || filter == SearchFilter::Issues)
                            && parsed_for_filter.show_issues();
                        let show_prs_sec = (filter == SearchFilter::All
                            || filter == SearchFilter::PullRequests)
                            && parsed_for_filter.show_prs();
                        let any_loading = (show_repos_sec && repos.read().is_none())
                            || (show_snippets_sec && snippets.read().is_none())
                            || (show_issues_sec && issues.read().is_none())
                            || (show_prs_sec && prs.read().is_none());
                        let visible_count = match filter {
                            SearchFilter::All => total_count,
                            SearchFilter::Repositories => repo_count,
                            SearchFilter::Snippets => snippet_count,
                            SearchFilter::Issues => issue_count,
                            SearchFilter::PullRequests => pr_count,
                        };
                        rsx! {
                            div { class: "space-y-6",
                                if show_repos_sec && (repo_count > 0 || repos.read().is_none() || matches!(&*repos.read(), Some(Err(_)))) {
                                    ResultSection { title: "Repositories",
                                        match &*repos.read() {
                                            Some(Ok(_)) => rsx! {
                                                div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                                                    for repo in visible_repos.iter() {
                                                        CodeRepoCard { key: "{repo.event_id}", repo: repo.clone(), show_wot_cue: true }
                                                    }
                                                }
                                            },
                                            Some(Err(e)) => rsx! { p { class: "text-sm text-destructive", "{e}" } },
                                            None => rsx! { LoadingItems {} },
                                        }
                                    }
                                }
                                if show_snippets_sec && (snippet_count > 0 || snippets.read().is_none() || matches!(&*snippets.read(), Some(Err(_)))) {
                                    ResultSection { title: "Code Snippets",
                                        match &*snippets.read() {
                                            Some(Ok(_)) => rsx! {
                                                div { class: "space-y-3",
                                                    for snippet in visible_snippets.iter() {
                                                        CodeSnippetCard { key: "{snippet.event_id}", snippet: snippet.clone(), show_wot_cue: true }
                                                    }
                                                }
                                            },
                                            Some(Err(e)) => rsx! { p { class: "text-sm text-destructive", "{e}" } },
                                            None => rsx! { LoadingItems {} },
                                        }
                                    }
                                }
                                if show_issues_sec && (issue_count > 0 || issues.read().is_none() || matches!(&*issues.read(), Some(Err(_)))) {
                                    ResultSection { title: "Issues",
                                        match &*issues.read() {
                                            Some(Ok(_)) => rsx! {
                                                div { class: "rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden divide-y divide-border/60",
                                                    for issue in visible_issues.iter() {
                                                        CodeIssueRow { key: "{issue.event_id}", issue: issue.clone() }
                                                    }
                                                }
                                            },
                                            Some(Err(e)) => rsx! { p { class: "text-sm text-destructive", "{e}" } },
                                            None => rsx! { LoadingItems {} },
                                        }
                                    }
                                }
                                if show_prs_sec && (pr_count > 0 || prs.read().is_none() || matches!(&*prs.read(), Some(Err(_)))) {
                                    ResultSection { title: "Pull Requests",
                                        match &*prs.read() {
                                            Some(Ok(_)) => rsx! {
                                                div { class: "rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden divide-y divide-border/60",
                                                    for pr in visible_prs.iter() {
                                                        CodePullRow { key: "{pr.event_id}", pr: pr.clone() }
                                                    }
                                                }
                                            },
                                            Some(Err(e)) => rsx! { p { class: "text-sm text-destructive", "{e}" } },
                                            None => rsx! { LoadingItems {} },
                                        }
                                    }
                                }
                                if visible_count == 0 && !any_loading {
                                    div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center space-y-3",
                                        icons::SearchCircleIcon { class: "w-9 h-9 text-muted-foreground mx-auto".to_string() }
                                        h3 { class: "font-semibold text-base", "No Results Found" }
                                        p { class: "text-sm text-muted-foreground",
                                            "No matches for \"{query}\"."
                                        }
                                        if wot_active && raw_total > 0 {
                                            button {
                                                r#type: "button",
                                                class: "px-4 py-1.5 text-xs font-semibold rounded-full bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                                onclick: move |_| wot_only.set(false),
                                                "Show all ({raw_total} outside WoT)"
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

#[component]
fn FilterChip(
    label: &'static str,
    count: usize,
    active: bool,
    onclick: EventHandler<MouseEvent>,
) -> Element {
    let class = if active {
        "px-3 py-1.5 text-xs font-semibold rounded-full bg-primary text-primary-foreground inline-flex items-center gap-1.5 shrink-0 cursor-pointer"
    } else {
        "px-3 py-1.5 text-xs font-medium rounded-full bg-muted text-muted-foreground hover:bg-accent transition inline-flex items-center gap-1.5 shrink-0 cursor-pointer"
    };
    rsx! {
        button { r#type: "button", class: "{class}", onclick: move |e| onclick.call(e),
            "{label}"
            span { class: if active { "px-1.5 py-0.5 text-[10px] rounded-full bg-primary-foreground/20 tabular-nums" } else { "px-1.5 py-0.5 text-[10px] rounded-full bg-background tabular-nums" },
                "{count}"
            }
        }
    }
}

#[component]
fn ResultSection(title: &'static str, children: Element) -> Element {
    rsx! {
        div { class: "space-y-3",
            h2 { class: "font-semibold text-base text-foreground", "{title}" }
            {children}
        }
    }
}

#[component]
fn EmptySearch() -> Element {
    rsx! {
        div { class: "nb-orb-surface rounded-2xl border border-border/60 p-10 text-center space-y-2",
            icons::MagnifierAltIcon { class: "w-9 h-9 text-muted-foreground mx-auto".to_string() }
            h3 { class: "font-semibold text-base", "Search Code" }
            p { class: "text-sm text-muted-foreground",
                "Try queries like `rust`, `is:open label:bug`, `type:snippet`, or `author:npub1...`"
            }
        }
    }
}

#[component]
fn LoadingItems() -> Element {
    rsx! {
        div { class: "space-y-3 animate-pulse",
            for i in 0..3 {
                div { key: "{i}", class: "p-4 rounded-2xl bg-card border border-border/60",
                    div { class: "h-4 bg-muted rounded w-2/3 mb-2" }
                    div { class: "h-3 bg-muted rounded w-1/2" }
                }
            }
        }
    }
}
