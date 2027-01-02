//! The sticky header a code page starts with: the way back, what the page
//! is, and — where it has one — the thing it offers to do.

use crate::components::icons::{ArrowLeftIcon, IssueIcon, PlusIcon, PullRequestIcon};
use crate::components::PublishQueueIndicator;
use dioxus::prelude::*;

/// The small picture beside a code page's title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeIcon {
    Issue,
    PullRequest,
}

impl CodeIcon {
    fn show(self) -> Element {
        match self {
            Self::Issue => rsx! {
                IssueIcon { class: "w-5 h-5".to_string() }
            },
            Self::PullRequest => rsx! {
                PullRequestIcon { class: "w-5 h-5".to_string() }
            },
        }
    }
}

/// What a page's header offers to do: go to `to`, under `label`.
#[derive(Clone, Debug, PartialEq)]
pub struct CodeHeaderAction {
    pub label: String,
    pub to: crate::route_paths::RoutePath,
}

/// A code page's header. `trailing` sits at the right of the title where
/// `action` would — for what is not a link, a form's publish button.
/// `children` are further rows of it — a search box, tabs — under the title.
#[component]
pub fn CodePageHeader(
    back_to: crate::route_paths::RoutePath,
    back_label: String,
    title: String,
    icon: CodeIcon,
    #[props(default)]
    subtitle: Option<String>,
    #[props(default)]
    action: Option<CodeHeaderAction>,
    #[props(default)]
    trailing: Option<Element>,
    #[props(default)]
    children: Element,
) -> Element {
    rsx! {
        header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
            div { class: "h-[52px] px-3 sm:px-4 flex items-center justify-between gap-2.5",
                div { class: "flex items-center gap-2.5 min-w-0",
                    Link {
                        to: back_to,
                        class: "p-1.5 -ml-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0",
                        aria_label: "{back_label}",
                        ArrowLeftIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "min-w-0",
                        h1 { class: "text-base sm:text-lg font-bold tracking-tight flex items-center gap-2 truncate",
                            {icon.show()}
                            span { class: "truncate", "{title}" }
                        }
                        if let Some(subtitle) = subtitle.as_ref() {
                            p { class: "text-xs text-muted-foreground truncate leading-tight", "{subtitle}" }
                        }
                    }
                }
                div { class: "flex items-center gap-1.5 shrink-0",
                    if let Some(action) = action {
                        Link {
                            to: action.to,
                            class: "px-3 py-1.5 text-xs sm:text-sm font-medium bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition flex items-center gap-1",
                            PlusIcon { class: "w-4 h-4".to_string() }
                            "{action.label}"
                        }
                    }
                    {trailing}
                    div { class: "lg:hidden",
                        PublishQueueIndicator {}
                    }
                }
            }
            {children}
        }
    }
}
