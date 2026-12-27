//! A list of issues or of pull requests — one repository's, or the reader's
//! own across all of them: the filtering both share, and the frame each is
//! drawn in.

use nostrblue_protocol::CompactSortExt;
use crate::components::code::page_header::{CodeIcon, CodePageHeader};
use crate::components::code::{FilterBar, StatusFilter};
use crate::components::icons::{CheckCircleIcon, InfoIcon, IssueIcon, PullRequestIcon};
use crate::hooks::{GlobalFilters, GlobalTab, ItemFilters, OpenClosed};
use crate::routes::Route;
use crate::utils::nip34::{Issue, IssueStatus, PullRequest};
use dioxus::prelude::*;

/// An issue or a pull request, as a list of them reads it.
pub trait CodeItem: Clone + PartialEq + 'static {
    fn status(&self) -> IssueStatus;
    fn labels(&self) -> &[String];
    fn display_title(&self) -> String;
    fn content(&self) -> &str;
}

impl CodeItem for Issue {
    fn status(&self) -> IssueStatus {
        self.status
    }

    fn labels(&self) -> &[String] {
        &self.labels
    }

    fn display_title(&self) -> String {
        Issue::display_title(self)
    }

    fn content(&self) -> &str {
        &self.content
    }
}

impl CodeItem for PullRequest {
    fn status(&self) -> IssueStatus {
        self.status
    }

    fn labels(&self) -> &[String] {
        &self.labels
    }

    fn display_title(&self) -> String {
        PullRequest::display_title(self)
    }

    fn content(&self) -> &str {
        &self.content
    }
}

/// An open item — a drafted one counts as open.
pub fn is_open(status: IssueStatus) -> bool {
    matches!(status, IssueStatus::Open | IssueStatus::Draft)
}

/// A closed item — an applied one counts as closed.
pub fn is_closed(status: IssueStatus) -> bool {
    matches!(status, IssueStatus::Closed | IssueStatus::Applied)
}

/// The items that pass the three filters: the status, the text (in the
/// title, the content or a label) and the labels chosen (any of them).
pub fn filter_items<T: CodeItem>(
    items: &[T],
    status: StatusFilter,
    query: &str,
    selected_labels: &[String],
) -> Vec<T> {
    let query = query.to_lowercase();
    items
        .iter()
        .filter(|item| match status {
            StatusFilter::Open => is_open(item.status()),
            StatusFilter::Closed => is_closed(item.status()),
            StatusFilter::All => true,
        })
        .filter(|item| {
            query.is_empty()
                || item.display_title().to_lowercase().contains(&query)
                || item.content().to_lowercase().contains(&query)
                || item
                    .labels()
                    .iter()
                    .any(|label| label.to_lowercase().contains(&query))
        })
        .filter(|item| {
            selected_labels.is_empty()
                || selected_labels.iter().any(|selected| {
                    item.labels()
                        .iter()
                        .any(|label| label.eq_ignore_ascii_case(selected))
                })
        })
        .cloned()
        .collect()
}

/// Every label on `items`, each once whatever its case, in order.
pub fn labels_of<T: CodeItem>(items: &[T]) -> Vec<String> {
    let mut labels: Vec<String> = items
        .iter()
        .flat_map(|item| item.labels().iter().cloned())
        .collect();
    labels.sort_compact_by_key(|label| label.to_ascii_lowercase());
    labels.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    labels
}

/// What a list is a list of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    Issues,
    PullRequests,
}

impl ItemKind {
    /// What the page calls them.
    pub fn plural(self) -> &'static str {
        match self {
            Self::Issues => "issues",
            Self::PullRequests => "pull requests",
        }
    }

    /// The plural, as a heading starts it.
    pub fn titled(self) -> String {
        let plural = self.plural();
        format!("{}{}", plural[..1].to_uppercase(), &plural[1..])
    }

    /// What it says when the repository has none.
    fn none_yet(self) -> (&'static str, &'static str) {
        match self {
            Self::Issues => (
                "No Issues Yet",
                "No issues have been created for this repository.",
            ),
            Self::PullRequests => ("No Pull Requests", "No pull requests yet."),
        }
    }

    fn icon(self) -> CodeIcon {
        match self {
            Self::Issues => CodeIcon::Issue,
            Self::PullRequests => CodeIcon::PullRequest,
        }
    }
}

/// A circle with a picture in it, as a list's empty states start.
#[component]
fn StateIcon(tone: &'static str, children: Element) -> Element {
    rsx! {
        div { class: "w-16 h-16 mx-auto mb-4 rounded-full flex items-center justify-center {tone}",
            {children}
        }
    }
}

/// The first page on its way.
#[component]
pub fn ItemListSkeleton(
    #[props(default = 3)]
    rows: usize,
) -> Element {
    rsx! {
        div { class: "space-y-2 animate-pulse",
            for i in 0..rows {
                div { key: "{i}", class: "p-4 border border-border rounded-lg",
                    div { class: "h-4 bg-muted rounded w-2/3 mb-3" }
                    div { class: "h-3 bg-muted rounded w-1/3" }
                }
            }
        }
    }
}

/// A repository's list under its filters: the failure to load it, the first
/// page on its way, or the filter bar over the rows — and what to say when
/// there are none. `children` are the rows of what passed the filters.
#[component]
pub fn CodeItemListView(
    kind: ItemKind,
    filters: ItemFilters,
    loading: bool,
    error: Option<String>,
    /// Whether the repository has any at all, filters or not.
    any: bool,
    /// How many passed the filters.
    shown: usize,
    /// Load the list again, as the failure asks to.
    reload: Callback<()>,
    children: Element,
) -> Element {
    let title = kind.titled();
    let failed = format!("Failed to load {}", kind.plural());
    let none_match = format!("No Matching {title}");
    let no_match_line = format!("No {} match the current filters.", kind.plural());
    let (none_yet, none_yet_line) = kind.none_yet();
    let has_filters = !filters.search.read().is_empty()
        || !filters.selected_labels.read().is_empty()
        || any;
    rsx! {
        if let Some(err) = error.as_ref() {
            div { class: "text-center py-12",
                StateIcon { tone: "bg-destructive/10",
                    InfoIcon { class: "w-8 h-8 text-destructive".to_string() }
                }
                h3 { class: "font-semibold text-lg mb-2", "{failed}" }
                p { class: "text-muted-foreground text-sm", "{err}" }
                button {
                    class: "mt-4 px-4 py-2 bg-primary text-primary-foreground rounded-lg",
                    onclick: move |_| reload.call(()),
                    "Try Again"
                }
            }
        } else if loading {
            ItemListSkeleton {}
        } else {
            FilterBar {
                status_filter: *filters.status.read(),
                on_status_change: move |status| filters.status.set(status),
                search_query: filters.search.read().clone(),
                on_search_change: move |query| filters.search.set(query),
                open_count: *filters.open_count.read(),
                closed_count: *filters.closed_count.read(),
                available_labels: filters.available_labels.read().clone(),
                selected_labels: filters.selected_labels.read().clone(),
                on_label_toggle: Some(filters.toggle_label),
            }
            if shown == 0 {
                div { class: "text-center py-12",
                    StateIcon { tone: "bg-muted",
                        if kind == ItemKind::PullRequests {
                            PullRequestIcon { class: "w-8 h-8 text-muted-foreground".to_string() }
                        } else {
                            IssueIcon { class: "w-8 h-8 text-muted-foreground".to_string() }
                        }
                    }
                    h3 { class: "font-semibold text-lg mb-2",
                        if has_filters { "{none_match}" } else { "{none_yet}" }
                    }
                    p { class: "text-muted-foreground text-sm",
                        if has_filters { "{no_match_line}" } else { "{none_yet_line}" }
                    }
                }
            } else {
                div { class: "border border-border rounded-lg divide-y divide-border",
                    {children}
                }
            }
        }
    }
}

/// The reader's own list, across repositories: the ones they created or
/// the ones assigned to them, narrowed by status, text and label.
/// `children` are the rows of what passed the filters.
#[component]
pub fn CodeGlobalListView(
    kind: ItemKind,
    filters: GlobalFilters,
    loading: bool,
    error: Option<String>,
    /// How many passed the filters.
    shown: usize,
    children: Element,
) -> Element {
    let plural = kind.plural();
    let filter_placeholder = format!("Filter {plural}...");
    let open_label = format!("{} Open", *filters.open_count.read());
    let closed_label = format!("{} Closed", *filters.closed_count.read());
    let none = format!("No {plural} found");
    rsx! {
        div { class: "min-h-screen",
            CodePageHeader {
                back_to: Route::CodeHome {},
                back_label: "Back to code home".to_string(),
                title: kind.titled(),
                icon: kind.icon(),
                div { class: "px-4 pb-3",
                    input {
                        class: "w-full px-3 py-1.5 bg-muted rounded-lg text-sm focus:outline-none focus:ring-1 focus:ring-primary",
                        r#type: "text",
                        placeholder: "{filter_placeholder}",
                        aria_label: "Filter {plural}",
                        value: "{filters.search}",
                        oninput: move |evt| filters.search.set(evt.value()),
                    }
                }
                div { class: "px-4 pb-3 flex gap-4",
                    for (tab, label) in [(GlobalTab::Created, "Created"), (GlobalTab::Assigned, "Assigned")] {
                        button {
                            key: "{label}",
                            r#type: "button",
                            aria_pressed: if *filters.tab.read() == tab { "true" } else { "false" },
                            class: if *filters.tab.read() == tab {
                                "text-sm font-medium text-foreground border-b-2 border-primary pb-1"
                            } else {
                                "text-sm text-muted-foreground hover:text-foreground pb-1"
                            },
                            onclick: move |_| filters.choose_tab.call(tab),
                            "{label}"
                        }
                    }
                }
                div { class: "px-4 pb-3 flex gap-2",
                    button {
                        r#type: "button",
                        aria_pressed: if *filters.status.read() == OpenClosed::Open { "true" } else { "false" },
                        class: if *filters.status.read() == OpenClosed::Open {
                            "flex items-center gap-1.5 px-3 py-1.5 text-sm rounded-lg bg-accent text-foreground font-medium"
                        } else {
                            "flex items-center gap-1.5 px-3 py-1.5 text-sm rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent/50 transition"
                        },
                        onclick: move |_| filters.status.set(OpenClosed::Open),
                        if kind == ItemKind::PullRequests {
                            PullRequestIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                        } else {
                            IssueIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                        }
                        "{open_label}"
                    }
                    button {
                        r#type: "button",
                        aria_pressed: if *filters.status.read() == OpenClosed::Closed { "true" } else { "false" },
                        class: if *filters.status.read() == OpenClosed::Closed {
                            "flex items-center gap-1.5 px-3 py-1.5 text-sm rounded-lg bg-accent text-foreground font-medium"
                        } else {
                            "flex items-center gap-1.5 px-3 py-1.5 text-sm rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent/50 transition"
                        },
                        onclick: move |_| filters.status.set(OpenClosed::Closed),
                        CheckCircleIcon { class: "w-4 h-4 text-purple-500".to_string() }
                        "{closed_label}"
                    }
                }
            }
            if !filters.labels.read().is_empty() {
                div { class: "px-4 pb-3 flex flex-wrap gap-2",
                    button {
                        r#type: "button",
                        class: if filters.label.read().is_none() { "px-2 py-1 text-xs rounded-full bg-primary text-primary-foreground" } else { "px-2 py-1 text-xs rounded-full bg-accent text-accent-foreground hover:bg-accent/80" },
                        onclick: move |_| filters.choose_label.call(None),
                        "All"
                    }
                    for label in filters.labels.read().iter() {
                        {
                            let chosen = label.clone();
                            rsx! {
                                button {
                                    key: "{label}",
                                    r#type: "button",
                                    class: if filters.label.read().as_deref() == Some(label.as_str()) { "px-2 py-1 text-xs rounded-full bg-blue-500/20 text-blue-400 ring-1 ring-blue-400" } else { "px-2 py-1 text-xs rounded-full bg-blue-500/20 text-blue-400 hover:ring-1 hover:ring-blue-400/50" },
                                    onclick: move |_| filters.choose_label.call(Some(chosen.clone())),
                                    "{label}"
                                }
                            }
                        }
                    }
                }
            }
            if let Some(err) = error.as_ref() {
                div { class: "mx-4 mt-3 p-3 bg-destructive/10 border border-destructive/20 rounded-lg text-sm text-destructive",
                    "{err}"
                }
            }
            div { class: "p-4",
                if loading {
                    ItemListSkeleton { rows: 5 }
                } else if shown == 0 {
                    div { class: "text-center py-12",
                        p { class: "text-muted-foreground text-sm", "{none}" }
                    }
                } else {
                    div { class: "border border-border rounded-lg divide-y divide-border",
                        {children}
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(id: &str, status: IssueStatus, labels: &[&str], content: &str) -> Issue {
        Issue {
            repository_naddr: String::new(),
            content: content.to_string(),
            subject: None,
            euc: None,
            labels: labels.iter().map(|label| label.to_string()).collect(),
            assignees: Vec::new(),
            event_id: id.to_string(),
            pubkey: String::new(),
            created_at: 0,
            status,
            comment_count: 0,
        }
    }

    /// The three filters narrow in turn: status, text (title, content or a
    /// label), and the labels chosen — whatever anyone's case.
    #[test]
    fn the_filters_narrow_in_turn() {
        let items = vec![
            issue("open-bug", IssueStatus::Open, &["Bug"], "Crashes on start"),
            issue("draft", IssueStatus::Draft, &[], "Half written"),
            issue("closed", IssueStatus::Closed, &["docs"], "Typo"),
        ];
        let ids = |items: Vec<Issue>| -> Vec<String> {
            items.into_iter().map(|item| item.event_id).collect()
        };
        let none: Vec<String> = Vec::new();
        assert_eq!(ids(filter_items(&items, StatusFilter::Open, "", &none)), ["open-bug", "draft"]);
        assert_eq!(ids(filter_items(&items, StatusFilter::Closed, "", &none)), ["closed"]);
        assert_eq!(ids(filter_items(&items, StatusFilter::All, "", &none)).len(), 3);
        assert_eq!(ids(filter_items(&items, StatusFilter::All, "CRASHES", &none)), ["open-bug"]);
        // A label is text too.
        assert_eq!(ids(filter_items(&items, StatusFilter::All, "typo", &none)), ["closed"]);
        assert_eq!(
            ids(filter_items(&items, StatusFilter::All, "", &["BUG".to_string()])),
            ["open-bug"]
        );
        assert!(filter_items(&items, StatusFilter::Open, "", &["docs".to_string()]).is_empty());
    }

    /// Each label once, in order, whatever its case.
    #[test]
    fn labels_come_once_in_order() {
        let items = vec![
            issue("a", IssueStatus::Open, &["zeta", "Alpha"], ""),
            issue("b", IssueStatus::Open, &["alpha", "mid"], ""),
        ];
        assert_eq!(labels_of(&items), ["Alpha", "mid", "zeta"]);
        assert!(labels_of(&items[..0]).is_empty());
    }

    #[test]
    fn the_kind_names_its_items() {
        assert_eq!(ItemKind::Issues.plural(), "issues");
        assert_eq!(ItemKind::Issues.titled(), "Issues");
        assert_eq!(ItemKind::PullRequests.titled(), "Pull requests");
        assert_eq!(ItemKind::Issues.none_yet().0, "No Issues Yet");
        assert_eq!(ItemKind::PullRequests.none_yet().0, "No Pull Requests");
    }
}
