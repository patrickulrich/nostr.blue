//! Repository Tab Navigation Component
//!
//! Displays responsive tab navigation for repository pages: Overview, Code, Issues, PRs, Commits, etc.
//! Desktop: horizontal tab bar. Mobile: overflow dropdown for tabs that don't fit.
//! Styled to match gittr's tab-navigation.tsx pattern.
use crate::components::icons;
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
}
impl RepoTabIcon {
    fn render(self) -> Element {
        let cls = "w-4 h-4 shrink-0".to_string();
        match self {
            Self::Overview => rsx! { icons::BookIcon { class: cls } },
            Self::Code => rsx! {
                svg {
                    class: "{cls}",
                    "aria-hidden": "true",
                    xmlns: "http://www.w3.org/2000/svg",
                    width: "24",
                    height: "24",
                    view_box: "0 0 24 24",
                    fill: "none",
                    stroke: "currentColor",
                    stroke_width: "2",
                    stroke_linecap: "round",
                    stroke_linejoin: "round",
                    polyline { points: "16 18 22 12 16 6" }
                    polyline { points: "8 6 2 12 8 18" }
                }
            },
            Self::Issues => rsx! {
                svg {
                    class: "{cls}",
                    "aria-hidden": "true",
                    xmlns: "http://www.w3.org/2000/svg",
                    width: "24",
                    height: "24",
                    view_box: "0 0 24 24",
                    fill: "none",
                    stroke: "currentColor",
                    stroke_width: "2",
                    stroke_linecap: "round",
                    stroke_linejoin: "round",
                    circle { cx: "12", cy: "12", r: "10" }
                    circle { cx: "12", cy: "12", r: "1" }
                }
            },
            Self::Pulls => rsx! {
                svg {
                    class: "{cls}",
                    "aria-hidden": "true",
                    xmlns: "http://www.w3.org/2000/svg",
                    width: "24",
                    height: "24",
                    view_box: "0 0 24 24",
                    fill: "none",
                    stroke: "currentColor",
                    stroke_width: "2",
                    stroke_linecap: "round",
                    stroke_linejoin: "round",
                    circle { cx: "18", cy: "18", r: "3" }
                    circle { cx: "6", cy: "6", r: "3" }
                    path { d: "M13 6h3a2 2 0 0 1 2 2v7" }
                    line { x1: "6", y1: "9", x2: "6", y2: "21" }
                }
            },
            Self::Projects => rsx! {
                svg {
                    class: "{cls}",
                    "aria-hidden": "true",
                    xmlns: "http://www.w3.org/2000/svg",
                    width: "24",
                    height: "24",
                    view_box: "0 0 24 24",
                    fill: "none",
                    stroke: "currentColor",
                    stroke_width: "2",
                    stroke_linecap: "round",
                    stroke_linejoin: "round",
                    rect { x: "3", y: "3", width: "7", height: "18", rx: "1" }
                    rect { x: "14", y: "3", width: "7", height: "10", rx: "1" }
                }
            },
            Self::Commits => rsx! { icons::GitCommitIcon { class: cls } },
            Self::Discussions => rsx! {
                svg {
                    class: "{cls}",
                    "aria-hidden": "true",
                    xmlns: "http://www.w3.org/2000/svg",
                    width: "24",
                    height: "24",
                    view_box: "0 0 24 24",
                    fill: "none",
                    stroke: "currentColor",
                    stroke_width: "2",
                    stroke_linecap: "round",
                    stroke_linejoin: "round",
                    path { d: "M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" }
                }
            },
            Self::Releases => rsx! {
                svg {
                    class: "{cls}",
                    "aria-hidden": "true",
                    xmlns: "http://www.w3.org/2000/svg",
                    width: "24",
                    height: "24",
                    view_box: "0 0 24 24",
                    fill: "none",
                    stroke: "currentColor",
                    stroke_width: "2",
                    stroke_linecap: "round",
                    stroke_linejoin: "round",
                    path { d: "M20.59 13.41l-7.17 7.17a2 2 0 0 1-2.83 0L2 12V2h10l8.59 8.59a2 2 0 0 1 0 2.82z" }
                    line { x1: "7", y1: "7", x2: "7.01", y2: "7" }
                }
            },
            Self::Insights => rsx! {
                svg {
                    class: "{cls}",
                    "aria-hidden": "true",
                    xmlns: "http://www.w3.org/2000/svg",
                    width: "24",
                    height: "24",
                    view_box: "0 0 24 24",
                    fill: "none",
                    stroke: "currentColor",
                    stroke_width: "2",
                    stroke_linecap: "round",
                    stroke_linejoin: "round",
                    path { d: "M21.21 15.89A10 10 0 1 1 8 2.83" }
                    path { d: "M22 12A10 10 0 0 0 12 2v10z" }
                }
            },
            Self::Architecture => rsx! { icons::GridIcon { class: cls } },
            Self::Pages => rsx! { icons::GlobeIcon { class: cls } },
        }
    }
}
/// Tab configuration
#[derive(Clone, PartialEq)]
struct TabConfig {
    id: &'static str,
    label: &'static str,
    icon: RepoTabIcon,
    route: Route,
    count: Option<u32>,
}
/// Repository tab navigation with responsive overflow
#[component]
pub fn RepoTabNav(
    naddr: String,
    active_tab: String,
    #[props(default = None)] issue_count: Option<u32>,
    #[props(default = None)] pr_count: Option<u32>,
) -> Element {
    let mut show_overflow = use_signal(|| false);
    let tabs = [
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
    let overflow_tabs = &tabs[3.min(tabs.len())..];
    rsx! {
        div { class: "flex items-center gap-1 border-b border-border",
            div { class: "flex items-center",
                for (index , tab) in tabs.iter().enumerate() {
                    div {
                        key: "{tab.id}",
                        class: if index >= 3 { "hidden md:block" } else { "" },
                        TabItem {
                            config: tab.clone(),
                            is_active: active_tab == tab.id,
                        }
                    }
                }
            }
            if !overflow_tabs.is_empty() {
                div { class: "md:hidden relative ml-auto",
                    button {
                        class: "flex items-center gap-1 px-3 py-2 text-sm text-muted-foreground hover:text-foreground",
                        onclick: move |_| {
                            let current = *show_overflow.read();
                            show_overflow.set(!current);
                        },
                        svg {
                            "aria-hidden": "true",
                            class: "w-4 h-4",
                            xmlns: "http://www.w3.org/2000/svg",
                            width: "24",
                            height: "24",
                            view_box: "0 0 24 24",
                            fill: "none",
                            stroke: "currentColor",
                            stroke_width: "2",
                            stroke_linecap: "round",
                            stroke_linejoin: "round",
                            circle { cx: "12", cy: "12", r: "1" }
                            circle { cx: "19", cy: "12", r: "1" }
                            circle { cx: "5", cy: "12", r: "1" }
                        }
                    }
                    if *show_overflow.read() {
                        div {
                            class: "absolute right-0 top-full mt-1 w-48 bg-background border border-border rounded-lg shadow-lg z-50",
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
/// Individual tab item
#[component]
fn TabItem(config: TabConfig, is_active: bool) -> Element {
    let base_class = if is_active {
        "flex items-center gap-1.5 px-4 py-2.5 text-sm font-medium border-b-2 border-primary text-foreground -mb-px"
    } else {
        "flex items-center gap-1.5 px-4 py-2.5 text-sm text-muted-foreground hover:text-foreground hover:bg-accent/50 transition -mb-px border-b-2 border-transparent"
    };
    rsx! {
        Link { to: config.route.clone(), class: "{base_class}",
            {config.icon.render()}
            span { class: "hidden sm:inline", "{config.label}" }
            if let Some(count) = config.count {
                if count > 0 {
                    span { class: "ml-1 px-1.5 py-0.5 text-xs rounded-full bg-muted text-muted-foreground",
                        "{count}"
                    }
                }
            }
        }
    }
}
/// Overflow menu tab item
#[component]
fn OverflowTabItem(config: TabConfig, is_active: bool) -> Element {
    let base_class = if is_active {
        "flex items-center gap-2 w-full px-3 py-2 text-sm font-medium text-primary bg-primary/10"
    } else {
        "flex items-center gap-2 w-full px-3 py-2 text-sm text-foreground hover:bg-accent transition"
    };
    rsx! {
        Link { to: config.route.clone(), class: "{base_class}",
            {config.icon.render()}
            span { "{config.label}" }
            if let Some(count) = config.count {
                if count > 0 {
                    span { class: "ml-auto px-1.5 py-0.5 text-xs rounded-full bg-muted text-muted-foreground",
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
        div { class: "flex items-center gap-1 text-sm",
            for (id , label , route) in tabs.iter() {
                Link {
                    key: "{id}",
                    to: route.clone(),
                    class: if active_tab == *id { "px-2 py-1 rounded text-primary font-medium" } else { "px-2 py-1 rounded text-muted-foreground hover:text-foreground hover:bg-accent/50 transition" },
                    "{label}"
                }
            }
        }
    }
}
