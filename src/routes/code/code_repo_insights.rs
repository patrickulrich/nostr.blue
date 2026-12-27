//! Repository Insights & Dependencies Page
//!
//! Shows live star count, issues/PR stats, universal commit count (REST + GitService),
//! clickable activity timeline, maintainers with `UserAvatar`/`WotAuthorCue`,
//! and automatic manifest dependency viewer (`Cargo.toml`/`package.json`/`go.mod`/`requirements.txt`)
//! with opt-in OSV.dev vulnerability auditing.
use nostrblue_protocol::CompactSortExt;
use crate::components::code::dependency_viewer::{parse_dependencies, Dependency};
use crate::components::code::{CodeAuthorRow, CodeRepoShell, DependencyViewer};
use crate::components::{icons, UserAvatar, WotAuthorCue};
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::services::git_hosting::stars::fetch_star_count;
use crate::services::git_hosting::{
    fetch_repo_issues, fetch_repo_prs, fetch_repository, file_fetcher, git_service,
};
use crate::stores::{auth_store, nostr_client, profiles};
use crate::utils::format::format_npub_short;
use crate::utils::nip34::{decode_naddr, Issue, IssueStatus, PullRequest, Repository};
use dioxus::prelude::*;

const MANIFEST_CANDIDATES: &[&str] = &["Cargo.toml", "package.json", "go.mod", "requirements.txt"];

#[component]
pub fn CodeRepoInsights(naddr: String) -> Element {
    let mut repo_result = use_signal(|| None::<Result<Repository, String>>);
    let mut reload_tick = use_signal(|| 0u32);
    let repo_gen = use_stale_guard();
    let tick = *reload_tick.read();

    use_effect(use_reactive((&naddr, &tick), move |(naddr, _)| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let generation = repo_gen.bump();
        repo_result.set(None);
        spawn(async move {
            let result = fetch_repository(&naddr).await;
            if repo_gen.current() == generation {
                repo_result.set(Some(result));
            }
        });
    }));

    let repo_opt = repo_result.read().as_ref().and_then(|r| r.as_ref().ok()).cloned();
    let is_owner = auth_store::get_pubkey()
        .zip(repo_opt.as_ref())
        .is_some_and(|(pk, r)| pk.eq_ignore_ascii_case(&r.pubkey));

    rsx! {
        CodeRepoShell {
            naddr: naddr.clone(),
            title: "Insights".to_string(),
            subtitle: repo_opt.as_ref().map(|r| r.display_name().to_string()),
            title_icon: Some(rsx! { icons::BoltIcon { class: "w-4 h-4".to_string() } }),
            active_tab: Some("insights".to_string()),
            is_owner,
            issue_count: repo_opt.as_ref().map(|r| r.issue_count),
            pr_count: repo_opt.as_ref().map(|r| r.pr_count),

            match repo_result.read().as_ref() {
                Some(Ok(r)) if *nostr_client::CLIENT_INITIALIZED.read() => rsx! {
                    InsightsContent { repo: r.clone(), naddr: naddr.clone() }
                },
                Some(Err(e)) => rsx! {
                    ErrorState {
                        message: e.clone(),
                        on_retry: move |_| reload_tick.with_mut(|n| *n = n.wrapping_add(1)),
                    }
                },
                _ => rsx! { LoadingSkeleton {} },
            }
        }
    }
}

#[component]
fn InsightsContent(repo: Repository, naddr: String) -> Element {
    let mut issues = use_signal(Vec::<Issue>::new);
    let mut prs = use_signal(Vec::<PullRequest>::new);
    let mut commit_count = use_signal(|| None::<usize>);
    let mut star_count = use_signal(|| repo.star_count);
    let mut manifest_deps = use_signal(|| None::<(String, Vec<Dependency>)>);
    let mut data_loading = use_signal(|| true);
    let request_gen = use_stale_guard();
    let mut issues_error = use_signal(|| None::<String>);
    let mut prs_error = use_signal(|| None::<String>);

    use_effect(use_reactive((&naddr, &repo), move |(n, r)| {
        let generation = request_gen.bump();
        data_loading.set(true);
        issues.set(Vec::new());
        prs.set(Vec::new());
        commit_count.set(None);
        manifest_deps.set(None);
        issues_error.set(None);
        prs_error.set(None);
        star_count.set(r.star_count);

        spawn(async move {
            let repo_for_commits = r.clone();
            let repo_for_deps = r.clone();
            let coord_opt = decode_naddr(&n).ok();

            let commit_future = async move {
                if let Ok(rest_commits) =
                    file_fetcher::fetch_commits_rest(&repo_for_commits, None, 100).await
                {
                    return Some(rest_commits.len());
                }
                if git_service::GitService::is_initialized()
                    && let Ok(log) = git_service::git_service()
                        .get_log(&repo_for_commits, None, 100)
                        .await
                {
                    return Some(log.len());
                }
                None
            };

            let star_future = async move {
                if let Some(ref coord) = coord_opt {
                    fetch_star_count(coord).await.ok()
                } else {
                    None
                }
            };

            let deps_future = async move {
                for &candidate in MANIFEST_CANDIDATES {
                    if let Ok(file_content) =
                        file_fetcher::fetch_file(&repo_for_deps, candidate, None).await
                    {
                        let parsed = parse_dependencies(candidate, &file_content);
                        if !parsed.is_empty() {
                            return Some((candidate.to_string(), parsed));
                        }
                    }
                }
                None
            };

            let (issues_result, prs_result, commits_opt, stars_opt, deps_opt) = futures::join!(
                fetch_repo_issues(&n),
                fetch_repo_prs(&n),
                commit_future,
                star_future,
                deps_future
            );
            if request_gen.current() != generation {
                return;
            }
            match issues_result {
                Ok(fetched) => issues.set(fetched),
                Err(e) => issues_error.set(Some(format!("Failed to fetch issues: {e}"))),
            }
            match prs_result {
                Ok(fetched) => prs.set(fetched),
                Err(e) => prs_error.set(Some(format!("Failed to fetch pull requests: {e}"))),
            }
            commit_count.set(commits_opt);
            if let Some(stars) = stars_opt {
                star_count.set(stars);
            }
            manifest_deps.set(deps_opt);
            data_loading.set(false);
        });
    }));

    let issues_read = issues.read();
    let prs_read = prs.read();
    let has_issues_error = issues_error.read().is_some();
    let has_prs_error = prs_error.read().is_some();

    let total_issues = (!has_issues_error).then_some(issues_read.len());
    let open_issues = (!has_issues_error).then_some(
        issues_read
            .iter()
            .filter(|i| i.status == IssueStatus::Open)
            .count(),
    );
    let closed_issues = (!has_issues_error).then_some(
        issues_read
            .iter()
            .filter(|i| i.status == IssueStatus::Closed)
            .count(),
    );
    let total_prs = (!has_prs_error).then_some(prs_read.len());
    let open_prs = (!has_prs_error).then_some(
        prs_read
            .iter()
            .filter(|p| p.status == IssueStatus::Open)
            .count(),
    );
    let merged_prs = (!has_prs_error).then_some(
        prs_read
            .iter()
            .filter(|p| p.status == IssueStatus::Applied)
            .count(),
    );

    let maintainer_count = {
        let mut unique = std::collections::HashSet::new();
        unique.insert(repo.pubkey.clone());
        for m in &repo.maintainers {
            unique.insert(m.clone());
        }
        unique.len()
    };

    rsx! {
        div { class: "space-y-6",
            if *data_loading.read() {
                div { class: "space-y-4 animate-pulse",
                    div { class: "grid grid-cols-2 md:grid-cols-3 lg:grid-cols-5 gap-3",
                        for i in 0..5 {
                            div { key: "{i}", class: "h-24 bg-muted rounded-2xl" }
                        }
                    }
                    div { class: "h-48 bg-muted rounded-2xl" }
                }
            } else {
                if let Some(err) = issues_error.read().as_ref() {
                    div { class: "p-3 bg-destructive/10 border border-destructive/20 rounded-xl text-xs text-destructive",
                        "{err}"
                    }
                }
                if let Some(err) = prs_error.read().as_ref() {
                    div { class: "p-3 bg-destructive/10 border border-destructive/20 rounded-xl text-xs text-destructive",
                        "{err}"
                    }
                }

                // Stats grid
                div { class: "grid grid-cols-2 md:grid-cols-3 lg:grid-cols-5 gap-3",
                    StatCard {
                        label: "Issues",
                        value: total_issues.map(|n| n.to_string()).unwrap_or_else(|| "--".to_string()),
                        subtitle: match (open_issues, closed_issues) {
                            (Some(o), Some(c)) => format!("{o} open · {c} closed"),
                            _ => "unavailable".to_string(),
                        },
                        icon: StatIcon::Issues,
                        color: "text-emerald-500",
                    }
                    StatCard {
                        label: "Pull Requests",
                        value: total_prs.map(|n| n.to_string()).unwrap_or_else(|| "--".to_string()),
                        subtitle: match (open_prs, merged_prs) {
                            (Some(o), Some(m)) => format!("{o} open · {m} merged"),
                            _ => "unavailable".to_string(),
                        },
                        icon: StatIcon::PullRequests,
                        color: "text-purple-500",
                    }
                    StatCard {
                        label: "Commits",
                        value: match *commit_count.read() {
                            Some(c) => c.to_string(),
                            None => "N/A".to_string(),
                        },
                        subtitle: if commit_count.read().is_some() {
                            "recent commits (up to 100)".to_string()
                        } else {
                            "clone in Code tab to inspect".to_string()
                        },
                        icon: StatIcon::Commits,
                        color: "text-blue-500",
                    }
                    StatCard {
                        label: "Maintainers",
                        value: maintainer_count.to_string(),
                        subtitle: "with write access".to_string(),
                        icon: StatIcon::Maintainers,
                        color: "text-orange-500",
                    }
                    StatCard {
                        label: "Stars",
                        value: star_count.read().to_string(),
                        subtitle: "NIP-25 stars".to_string(),
                        icon: StatIcon::Stars,
                        color: "text-amber-500",
                    }
                }

                // Dependencies & OSV.dev audit (when manifest detected)
                if let Some((ref fname, ref deps)) = *manifest_deps.read() {
                    div { class: "rounded-2xl bg-card/50 border border-border/60 p-4 sm:p-5",
                        DependencyViewer {
                            deps: deps.clone(),
                            filename: fname.clone(),
                        }
                    }
                }

                // Recent Activity Timeline (clickable!)
                div { class: "space-y-3",
                    h2 { class: "text-base font-semibold flex items-center gap-2",
                        icons::ClockIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                        "Recent Activity"
                    }
                    ActivityTimeline {
                        issues: issues_read.clone(),
                        prs: prs_read.clone(),
                    }
                }

                // Maintainers Overview
                div { class: "space-y-3",
                    h2 { class: "text-base font-semibold flex items-center gap-2",
                        icons::UsersIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                        "Maintainers"
                    }
                    ContributorsOverview { repo: repo.clone() }
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum StatIcon {
    Issues,
    PullRequests,
    Commits,
    Maintainers,
    Stars,
}

impl StatIcon {
    fn render(self, color: &'static str) -> Element {
        let cls = format!("w-4 h-4 shrink-0 {color}");
        match self {
            Self::Issues => rsx! { icons::InfoCircleIcon { class: cls } },
            Self::PullRequests => rsx! { icons::PullRequestIcon { class: cls } },
            Self::Commits => rsx! { icons::GitCommitIcon { class: cls } },
            Self::Maintainers => rsx! { icons::UsersIcon { class: cls } },
            Self::Stars => rsx! { icons::StarIcon { class: cls } },
        }
    }
}

#[component]
fn StatCard(
    label: String,
    value: String,
    subtitle: String,
    icon: StatIcon,
    color: &'static str,
) -> Element {
    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-3.5",
            div { class: "flex items-center gap-2 mb-1.5",
                {icon.render(color)}
                span { class: "text-xs font-medium text-muted-foreground", "{label}" }
            }
            div { class: "text-2xl font-bold text-foreground tabular-nums", "{value}" }
            div { class: "text-xs text-muted-foreground mt-0.5 truncate", "{subtitle}" }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum EntryKind {
    Issue,
    PullRequest,
}

#[derive(Clone, PartialEq)]
struct TimelineEntry {
    event_id: String,
    kind: EntryKind,
    title: String,
    pubkey: String,
    created_at: u64,
    status: IssueStatus,
}

#[component]
fn ActivityTimeline(issues: Vec<Issue>, prs: Vec<PullRequest>) -> Element {
    let mut entries: Vec<TimelineEntry> = Vec::new();
    for issue in issues.iter() {
        entries.push(TimelineEntry {
            event_id: issue.event_id.clone(),
            kind: EntryKind::Issue,
            title: issue.display_title(),
            pubkey: issue.pubkey.clone(),
            created_at: issue.created_at,
            status: issue.status,
        });
    }
    for pr in prs.iter() {
        entries.push(TimelineEntry {
            event_id: pr.event_id.clone(),
            kind: EntryKind::PullRequest,
            title: pr.display_title(),
            pubkey: pr.pubkey.clone(),
            created_at: pr.created_at,
            status: pr.status,
        });
    }
    entries.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
    entries.truncate(12);

    if entries.is_empty() {
        return rsx! {
            div { class: "rounded-2xl bg-card border border-border/60 text-center py-8 text-sm text-muted-foreground",
                "No recent activity found."
            }
        };
    }

    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 divide-y divide-border/60 overflow-hidden",
            for entry in entries.iter() {
                TimelineRow { key: "{entry.event_id}", entry: entry.clone() }
            }
        }
    }
}

#[component]
fn TimelineRow(entry: TimelineEntry) -> Element {
    let type_label = match entry.kind {
        EntryKind::Issue => "Issue",
        EntryKind::PullRequest => "PR",
    };
    let status_bg = entry.status.bg_class();
    let route = Route::AddressViewer {
        address: crate::utils::nips::nip19_urls::note_route_id(&entry.event_id, None),
    };

    rsx! {
        Link {
            to: route,
            class: "flex items-center gap-3 p-3.5 hover:bg-accent/50 transition",
            match entry.kind {
                EntryKind::Issue => rsx! {
                    icons::InfoCircleIcon { class: "w-4 h-4 shrink-0 text-emerald-500".to_string() }
                },
                EntryKind::PullRequest => rsx! {
                    icons::PullRequestIcon { class: "w-4 h-4 shrink-0 text-purple-500".to_string() }
                },
            }
            span {
                class: "w-2 h-2 rounded-full shrink-0 {status_bg}",
                title: entry.status.label(),
            }
            div { class: "flex-1 min-w-0 space-y-1",
                div { class: "flex items-center gap-2 min-w-0",
                    span { class: "text-[11px] uppercase tracking-wider text-muted-foreground font-semibold shrink-0",
                        "{type_label}"
                    }
                    span { class: "text-sm font-medium text-foreground truncate", "{entry.title}" }
                }
                CodeAuthorRow {
                    pubkey: entry.pubkey.clone(),
                    timestamp: Some(entry.created_at),
                    show_wot_cue: true,
                    avatar_class: "w-4 h-4".to_string(),
                    link_to_profile: false,
                }
            }
        }
    }
}

#[component]
fn ContributorsOverview(repo: Repository) -> Element {
    let mut seen = std::collections::HashSet::new();
    seen.insert(repo.pubkey.clone());
    let mut pubkeys = vec![repo.pubkey.clone()];
    for m in &repo.maintainers {
        if seen.insert(m.clone()) {
            pubkeys.push(m.clone());
        }
    }
    rsx! {
        div { class: "grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-3",
            for pubkey in pubkeys.iter() {
                ContributorCard {
                    key: "{pubkey}",
                    pubkey: pubkey.clone(),
                    is_owner: *pubkey == repo.pubkey,
                }
            }
        }
    }
}

#[component]
fn ContributorCard(pubkey: String, is_owner: bool) -> Element {
    let pk_req = pubkey.clone();
    use_effect(use_reactive(&pk_req, move |pk| {
        profiles::queue_profile_request(pk);
    }));
    let profile = profiles::get_cached_profile_tracked(&pubkey);
    let name = profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .unwrap_or_else(|| format_npub_short(&pubkey));
    let picture = profile.as_ref().and_then(|p| p.picture.clone());
    let nip05 = profile.as_ref().and_then(|p| p.nip05.clone());

    rsx! {
        Link {
            to: Route::AddressViewer {
                address: crate::utils::nips::nip19_urls::profile_route_id(&pubkey),
            },
            class: "flex items-center gap-3 p-3.5 rounded-2xl bg-card border border-border/60 hover:border-primary/40 hover:bg-accent/30 transition shadow-xs",
            UserAvatar {
                picture,
                name: name.clone(),
                class: "w-10 h-10 rounded-full shrink-0".to_string(),
                author_pubkey: Some(pubkey.clone()),
            }
            div { class: "flex-1 min-w-0",
                div { class: "flex items-center gap-1.5 min-w-0",
                    span { class: "text-sm font-medium truncate", "{name}" }
                    WotAuthorCue { author_pubkey: pubkey.clone() }
                    if is_owner {
                        span { class: "text-[11px] px-1.5 py-0.5 bg-primary/10 text-primary rounded-full shrink-0", "Owner" }
                    } else {
                        span { class: "text-[11px] px-1.5 py-0.5 bg-muted text-muted-foreground rounded-full shrink-0", "Maintainer" }
                    }
                }
                p { class: "text-xs text-muted-foreground truncate mt-0.5 font-mono",
                    {nip05.unwrap_or_else(|| format_npub_short(&pubkey))}
                }
            }
        }
    }
}

#[component]
fn ErrorState(message: String, on_retry: EventHandler<MouseEvent>) -> Element {
    rsx! {
        div { class: "nb-orb-surface rounded-2xl border border-destructive/30 p-8 text-center space-y-4 max-w-lg mx-auto",
            icons::InfoCircleIcon { class: "w-10 h-10 mx-auto text-destructive".to_string() }
            h3 { class: "font-semibold text-base", "Failed to load insights" }
            p { class: "text-muted-foreground text-sm", "{message}" }
            button {
                r#type: "button",
                class: "px-4 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground cursor-pointer",
                onclick: move |e| on_retry.call(e),
                "Retry"
            }
        }
    }
}

#[component]
fn LoadingSkeleton() -> Element {
    rsx! {
        div { class: "space-y-6 animate-pulse",
            div { class: "grid grid-cols-2 md:grid-cols-3 lg:grid-cols-5 gap-3",
                for i in 0..5 {
                    div { key: "{i}", class: "h-24 bg-muted rounded-2xl" }
                }
            }
            div { class: "h-48 bg-muted rounded-2xl" }
        }
    }
}
