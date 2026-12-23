//! Repository Tab Navigation Component
//!
//! Displays responsive tab navigation for repository pages: Overview, Code, Issues, PRs,
//! Projects, Commits, Discussions, Releases, Insights, Architecture, Pages, and Settings (owner).
//! Uses `crates/icons` (zero inline SVGs) and `PopoverBackdrop` for the mobile overflow menu.
use crate::components::icons;
use crate::components::PopoverBackdrop;
use crate::routes::Route;
use dioxus::prelude::*;

#[derive(Clone, Copy, PartialEq)]
enum RepoTabIcon {
    Overview,
    Code,
    Issues,
    Pulls,
    Projects,
    Commits,
    Discussions,
    Releases,
    Insights,
    Architecture,
    Pages,
    Settings,
}

impl RepoTabIcon {
    fn render(self) -> Element {
        let cls = "w-4 h-4 shrink-0".to_string();
        match self {
            Self::Overview => rsx! { icons::BookIcon { class: cls } },
            Self::Code => rsx! { icons::CodeBracketIcon { class: cls } },
            Self::Issues => rsx! { icons::IssueIcon { class: cls } },
            Self::Pulls => rsx! { icons::PullRequestIcon { class: cls } },
            Self::Projects => rsx! { icons::KanbanIcon { class: cls } },
            Self::Commits => rsx! { icons::GitCommitIcon { class: cls } },
            Self::Discussions => rsx! { icons::CommentIcon { class: cls } },
            Self::Releases => rsx! { icons::TagIcon { class: cls } },
            Self::Insights => rsx! { icons::BarChartIcon { class: cls } },
            Self::Architecture => rsx! { icons::GridIcon { class: cls } },
            Self::Pages => rsx! { icons::GlobeIcon { class: cls } },
            Self::Settings => rsx! { icons::SettingsIcon { class: cls } },
        }
    }
}

#[derive(Clone, PartialEq)]
struct TabConfig {
    id: &'static str,
    label: &'static str,
    icon: RepoTabIcon,
    route: Route,
    count: Option<u32>,
}

/// Repository tab navigation with responsive overflow and optional owner Settings tab.
#[component]
pub fn RepoTabNav(
    naddr: String,
    active_tab: String,
    #[props(default = None)] issue_count: Option<u32>,
    #[props(default = None)] pr_count: Option<u32>,
    #[props(default = false)] is_owner: bool,
) -> Element {
    let mut show_overflow = use_signal(|| false);
    let mut tabs = vec![
        TabConfig {
            id: "overview",
            label: "Overview",
            icon: RepoTabIcon::Overview,
            route: Route::AddressViewer {
                address: naddr.clone(),
            },
            count: None,
        },
        TabConfig {
            id: "code",
            label: "Code",
            icon: RepoTabIcon::Code,
            route: Route::CodeRepoTree {
                naddr: naddr.clone(),
                git_ref: "HEAD".to_string(),
                path: vec![],
            },
            count: None,
        },
        TabConfig {
            id: "issues",
            label: "Issues",
            icon: RepoTabIcon::Issues,
            route: Route::CodeRepoIssues {
                naddr: naddr.clone(),
            },
            count: issue_count,
        },
        TabConfig {
            id: "pulls",
            label: "Pull Requests",
            icon: RepoTabIcon::Pulls,
            route: Route::CodeRepoPulls {
                naddr: naddr.clone(),
            },
            count: pr_count,
        },
        TabConfig {
            id: "projects",
            label: "Projects",
            icon: RepoTabIcon::Projects,
            route: Route::CodeRepoProjects {
                naddr: naddr.clone(),
            },
            count: None,
        },
        TabConfig {
            id: "commits",
            label: "Commits",
            icon: RepoTabIcon::Commits,
            route: Route::CodeRepoCommits {
                naddr: naddr.clone(),
            },
            count: None,
        },
        TabConfig {
            id: "discussions",
            label: "Discussions",
            icon: RepoTabIcon::Discussions,
            route: Route::CodeRepoDiscussions {
                naddr: naddr.clone(),
            },
            count: None,
        },
        TabConfig {
            id: "releases",
            label: "Releases",
            icon: RepoTabIcon::Releases,
            route: Route::CodeRepoReleases {
                naddr: naddr.clone(),
            },
            count: None,
        },
        TabConfig {
            id: "insights",
            label: "Insights",
            icon: RepoTabIcon::Insights,
            route: Route::CodeRepoInsights {
                naddr: naddr.clone(),
            },
            count: None,
        },
        TabConfig {
            id: "architecture",
            label: "Architecture",
            icon: RepoTabIcon::Architecture,
            route: Route::CodeRepoArchitecture {
                naddr: naddr.clone(),
            },
            count: None,
        },
        TabConfig {
            id: "pages",
            label: "Pages",
            icon: RepoTabIcon::Pages,
            route: Route::CodeRepoPages {
                naddr: naddr.clone(),
            },
            count: None,
        },
    ];
    if is_owner {
        tabs.push(TabConfig {
            id: "settings",
            label: "Settings",
            icon: RepoTabIcon::Settings,
            route: Route::CodeRepoSettings {
                naddr: naddr.clone(),
            },
            count: None,
        });
    }
    let overflow_tabs = &tabs[3.min(tabs.len())..];
    rsx! {
        div { class: "flex items-center gap-1 border-b border-border/70 bg-background/60 px-2 sm:px-3",
            div { class: "flex items-center overflow-x-auto scrollbar-hide min-w-0",
                for (index , tab) in tabs.iter().enumerate() {
                    div {
                        key: "{tab.id}",
                        class: if index >= 3 { "hidden md:block shrink-0" } else { "shrink-0" },
                        TabItem {
                            config: tab.clone(),
                            is_active: active_tab == tab.id,
                        }
                    }
                }
            }
            if !overflow_tabs.is_empty() {
                div { class: "md:hidden relative ml-auto shrink-0",
                    button {
                        r#type: "button",
                        class: "flex items-center gap-1 px-3 py-2 text-sm text-muted-foreground hover:text-foreground rounded-lg hover:bg-accent/60 transition cursor-pointer",
                        aria_label: "More repository tabs",
                        onclick: move |_| {
                            let current = *show_overflow.read();
                            show_overflow.set(!current);
                        },
                        icons::MoreHorizontalIcon { class: "w-4 h-4".to_string() }
                    }
                    if *show_overflow.read() {
                        PopoverBackdrop {
                            on_close: move |_| show_overflow.set(false),
                        }
                        div {
                            class: "absolute right-0 top-full mt-1 w-52 bg-popover text-popover-foreground border border-border rounded-2xl shadow-xl py-1.5 z-50",
                            onclick: move |_| show_overflow.set(false),
                            for tab in overflow_tabs.iter() {
                                OverflowTabItem {
                                    key: "{tab.id}",
                                    config: tab.clone(),
                                    is_active: active_tab == tab.id,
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
fn TabItem(config: TabConfig, is_active: bool) -> Element {
    let base_class = if is_active {
        "flex items-center gap-1.5 px-3.5 py-2.5 text-sm font-semibold border-b-2 border-primary text-foreground -mb-px whitespace-nowrap"
    } else {
        "flex items-center gap-1.5 px-3.5 py-2.5 text-sm text-muted-foreground hover:text-foreground hover:bg-accent/50 transition -mb-px border-b-2 border-transparent whitespace-nowrap"
    };
    rsx! {
        Link { to: config.route.clone(), class: "{base_class}",
            {config.icon.render()}
            span { class: "hidden sm:inline", "{config.label}" }
            if let Some(count) = config.count {
                if count > 0 {
                    span { class: "ml-1 px-1.5 py-0.5 text-xs rounded-full bg-muted text-muted-foreground tabular-nums",
                        "{count}"
                    }
                }
            }
        }
    }
}

#[component]
fn OverflowTabItem(config: TabConfig, is_active: bool) -> Element {
    let base_class = if is_active {
        "flex items-center gap-2.5 w-full px-3.5 py-2 text-sm font-medium text-primary bg-primary/10"
    } else {
        "flex items-center gap-2.5 w-full px-3.5 py-2 text-sm text-foreground hover:bg-accent transition"
    };
    rsx! {
        Link { to: config.route.clone(), class: "{base_class}",
            {config.icon.render()}
            span { "{config.label}" }
            if let Some(count) = config.count {
                if count > 0 {
                    span { class: "ml-auto px-1.5 py-0.5 text-xs rounded-full bg-muted text-muted-foreground tabular-nums",
                        "{count}"
                    }
                }
            }
        }
    }
}

/// Compact tab navigation for nested pages
#[component]
pub fn RepoTabNavCompact(naddr: String, active_tab: String) -> Element {
    let tabs = [
        (
            "overview",
            "Overview",
            Route::AddressViewer {
                address: naddr.clone(),
            },
        ),
        (
            "code",
            "Code",
            Route::CodeRepoTree {
                naddr: naddr.clone(),
                git_ref: "HEAD".to_string(),
                path: vec![],
            },
        ),
        (
            "issues",
            "Issues",
            Route::CodeRepoIssues {
                naddr: naddr.clone(),
            },
        ),
        (
            "pulls",
            "PRs",
            Route::CodeRepoPulls {
                naddr: naddr.clone(),
            },
        ),
        (
            "projects",
            "Projects",
            Route::CodeRepoProjects {
                naddr: naddr.clone(),
            },
        ),
        (
            "commits",
            "Commits",
            Route::CodeRepoCommits {
                naddr: naddr.clone(),
            },
        ),
        (
            "discussions",
            "Discussions",
            Route::CodeRepoDiscussions {
                naddr: naddr.clone(),
            },
        ),
        (
            "releases",
            "Releases",
            Route::CodeRepoReleases {
                naddr: naddr.clone(),
            },
        ),
        (
            "insights",
            "Insights",
            Route::CodeRepoInsights {
                naddr: naddr.clone(),
            },
        ),
        (
            "architecture",
            "Arch",
            Route::CodeRepoArchitecture {
                naddr: naddr.clone(),
            },
        ),
    ];
    rsx! {
        div { class: "flex items-center gap-1 text-sm overflow-x-auto scrollbar-hide",
            for (id , label , route) in tabs.iter() {
                Link {
                    key: "{id}",
                    to: route.clone(),
                    class: if active_tab == *id { "px-2 py-1 rounded text-primary font-medium shrink-0" } else { "px-2 py-1 rounded text-muted-foreground hover:text-foreground hover:bg-accent/50 transition shrink-0" },
                    "{label}"
                }
            }
        }
    }
}
