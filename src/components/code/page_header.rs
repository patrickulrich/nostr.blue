//! The sticky header a code page starts with: the way back, what the page
//! is, and — where it has one — the thing it offers to do.

use crate::components::icons::{
    ArrowLeftIcon, ChatBubbleIcon, EditIcon, FilePlusIcon, IssueIcon, PlusIcon, PullRequestIcon,
    SpinnerIcon,
};
use crate::routes::Route;
use dioxus::prelude::*;

/// The small picture beside a code page's title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeIcon {
    Issue,
    PullRequest,
    Discussion,
    Edit,
    NewFile,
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
            Self::Discussion => rsx! {
                ChatBubbleIcon { class: "w-5 h-5".to_string() }
            },
            Self::Edit => rsx! {
                EditIcon { class: "w-5 h-5".to_string() }
            },
            Self::NewFile => rsx! {
                FilePlusIcon { class: "w-5 h-5".to_string() }
            },
        }
    }
}

/// What a page's header offers to do: go to `to`, under `label`.
#[derive(Clone, Debug, PartialEq)]
pub struct CodeHeaderAction {
    pub label: String,
    pub to: Route,
}

/// A form's publish button: what it does while it publishes, and what it is
/// called otherwise.
#[component]
pub fn PublishButton(busy: Signal<bool>, label: &'static str, onclick: EventHandler<MouseEvent>) -> Element {
    rsx! {
        button {
            class: "px-4 py-1.5 text-sm bg-primary text-primary-foreground rounded-lg hover:opacity-90 transition disabled:opacity-50 disabled:cursor-not-allowed flex items-center gap-2",
            r#type: "button",
            disabled: *busy.read(),
            onclick: move |evt| onclick.call(evt),
            if *busy.read() {
                SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                "Publishing..."
            } else {
                "{label}"
            }
        }
    }
}

/// A code page's header. `trailing` sits at the right of the title where
/// `action` would — for what is not a link, a form's publish button.
/// `children` are further rows of it — a search box, tabs — under the title.
#[component]
pub fn CodePageHeader(
    back_to: Route,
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
        div { class: "sticky top-0 z-20 bg-background/80 backdrop-blur-sm border-b border-border",
            div { class: "p-4 flex items-center justify-between",
                div { class: "flex items-center gap-3",
                    Link {
                        to: back_to,
                        class: "text-muted-foreground hover:text-foreground",
                        aria_label: "{back_label}",
                        ArrowLeftIcon { class: "w-5 h-5".to_string() }
                    }
                    div {
                        h1 { class: "text-xl font-bold flex items-center gap-2",
                            {icon.show()}
                            "{title}"
                        }
                        if let Some(subtitle) = subtitle.as_ref() {
                            p { class: "text-sm text-muted-foreground", "{subtitle}" }
                        }
                    }
                }
                if let Some(action) = action {
                    Link {
                        to: action.to,
                        class: "px-3 py-1.5 text-sm bg-primary text-primary-foreground rounded-lg hover:opacity-90 transition flex items-center gap-1",
                        PlusIcon { class: "w-4 h-4".to_string() }
                        "{action.label}"
                    }
                }
                {trailing}
            }
            {children}
        }
    }
}
