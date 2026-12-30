//! Code Hosting vertical route wrappers and coarse `wasm-split` boundary.
//!
//! All `/code/*` routes and NIP-34/NIP-C0 address viewers dispatch through a
//! single `CODE_LOADER` split module (`module = "code"`) so `nostrblue-code`
//! stays out of first-visit `main.wasm`.

use std::sync::Once;

use dioxus::prelude::*;
use nostr::event::Event as NostrEvent;
use nostrblue_core::lifecycle;

use crate::components::lazy_vertical::LazyVerticalBoundary;

static CODE_CHUNK_INIT: Once = Once::new();

fn ensure_code_chunk_initialized() {
    CODE_CHUNK_INIT.call_once(|| {
        nostrblue_code::init();
        nostrblue_code::stores::code_store::load_watched_repos();
        lifecycle::register_vertical_prefs_adapter(
            "code_prefs",
            lifecycle::VerticalPrefsAdapter {
                apply_json: |val| {
                    if let Ok(prefs) = serde_json::from_value::<
                        nostrblue_code::stores::code_store::CodePrefsData,
                    >(val)
                    {
                        nostrblue_code::stores::code_store::apply_code_prefs(prefs);
                    }
                },
                snapshot_json: || {
                    let prefs = nostrblue_code::stores::code_store::CODE_PREFS.peek().clone();
                    serde_json::to_value(prefs).ok()
                },
            },
        );
        lifecycle::register_vertical_signal_reset_hook(|| {
            nostrblue_code::stores::code_store::clear_caches();
            nostrblue_code::stores::grasp_servers::reset_grasp_servers();
        });
    });
}

#[cfg(test)]
pub fn ensure_code_chunk_initialized_for_test() {
    ensure_code_chunk_initialized();
}

#[derive(Clone, PartialEq)]
pub enum CodeChunkArgs {
    Home,
    New,
    Stars,
    Bounties,
    Settings,
    GlobalIssues,
    GlobalPulls,
    Notifications,
    Explore,
    Repositories,
    Snippets,
    SnippetNew,
    Import,
    Search { q: String },
    RepoCommits { naddr: String },
    RepoCommit { naddr: String, sha: String },
    RepoIssues { naddr: String },
    IssueNew { naddr: String },
    RepoPulls { naddr: String },
    PullNew { naddr: String },
    RepoSettings { naddr: String },
    RepoInsights { naddr: String },
    RepoProjects { naddr: String },
    RepoBlame { naddr: String, git_ref: String, path: Vec<String> },
    RepoCompare { naddr: String },
    RepoUpload { naddr: String },
    RepoNewFile { naddr: String },
    RepoEditFile { naddr: String, git_ref: String, path: Vec<String> },
    RepoArchitecture { naddr: String },
    RepoReleases { naddr: String },
    RepoDiscussions { naddr: String },
    DiscussionNew { naddr: String },
    RepoTree { naddr: String, git_ref: String, path: Vec<String> },
    RepoBlob { naddr: String, git_ref: String, path: Vec<String> },
    UserProfile { pubkey: String },
    Pages,
    RepoPages { naddr: String },
    RepoViewer { naddr: String },
    IssueViewer { note_id: String },
    PullViewer { note_id: String },
    DiscussionViewer { note_id: String, prefetched_event: Option<Box<NostrEvent>> },
    SnippetViewer { note_id: String },
    CodeRepoCardFromEvent { event: Box<NostrEvent>, fallback_naddr: Option<String> },
    CodeSnippetEmbedFromEvent { event: Box<NostrEvent> },
}

fn render_code_chunk(args: CodeChunkArgs) -> Element {
    ensure_code_chunk_initialized();
    match args {
        CodeChunkArgs::Home => rsx! { nostrblue_code::routes::code::CodeHome {} },
        CodeChunkArgs::New => rsx! { nostrblue_code::routes::code::CodeNew {} },
        CodeChunkArgs::Stars => rsx! { nostrblue_code::routes::code::CodeStars {} },
        CodeChunkArgs::Bounties => rsx! { nostrblue_code::routes::code::CodeBounties {} },
        CodeChunkArgs::Settings => rsx! { nostrblue_code::routes::code::CodeSettings {} },
        CodeChunkArgs::GlobalIssues => rsx! { nostrblue_code::routes::code::CodeGlobalIssues {} },
        CodeChunkArgs::GlobalPulls => rsx! { nostrblue_code::routes::code::CodeGlobalPulls {} },
        CodeChunkArgs::Notifications => rsx! { nostrblue_code::routes::code::CodeNotifications {} },
        CodeChunkArgs::Explore => rsx! { nostrblue_code::routes::code::CodeExplore {} },
        CodeChunkArgs::Repositories => rsx! { nostrblue_code::routes::code::CodeRepositories {} },
        CodeChunkArgs::Snippets => rsx! { nostrblue_code::routes::code::CodeSnippets {} },
        CodeChunkArgs::SnippetNew => rsx! { nostrblue_code::routes::code::CodeSnippetNew {} },
        CodeChunkArgs::Import => rsx! { nostrblue_code::routes::code::CodeImport {} },
        CodeChunkArgs::Search { q } => rsx! { nostrblue_code::routes::code::CodeSearch { q } },
        CodeChunkArgs::RepoCommits { naddr } => {
            rsx! { nostrblue_code::routes::code::CodeRepoCommits { naddr } }
        }
        CodeChunkArgs::RepoCommit { naddr, sha } => {
            rsx! { nostrblue_code::routes::code::CodeRepoCommit { naddr, sha } }
        }
        CodeChunkArgs::RepoIssues { naddr } => {
            rsx! { nostrblue_code::routes::code::CodeRepoIssues { naddr } }
        }
        CodeChunkArgs::IssueNew { naddr } => {
            rsx! { nostrblue_code::routes::code::CodeIssueNew { naddr } }
        }
        CodeChunkArgs::RepoPulls { naddr } => {
            rsx! { nostrblue_code::routes::code::CodeRepoPulls { naddr } }
        }
        CodeChunkArgs::PullNew { naddr } => {
            rsx! { nostrblue_code::routes::code::CodePullNew { naddr } }
        }
        CodeChunkArgs::RepoSettings { naddr } => {
            rsx! { nostrblue_code::routes::code::CodeRepoSettings { naddr } }
        }
        CodeChunkArgs::RepoInsights { naddr } => {
            rsx! { nostrblue_code::routes::code::CodeRepoInsights { naddr } }
        }
        CodeChunkArgs::RepoProjects { naddr } => {
            rsx! { nostrblue_code::routes::code::CodeRepoProjects { naddr } }
        }
        CodeChunkArgs::RepoBlame { naddr, git_ref, path } => {
            rsx! { nostrblue_code::routes::code::CodeRepoBlame { naddr, git_ref, path } }
        }
        CodeChunkArgs::RepoCompare { naddr } => {
            rsx! { nostrblue_code::routes::code::CodeRepoCompare { naddr } }
        }
        CodeChunkArgs::RepoUpload { naddr } => {
            rsx! { nostrblue_code::routes::code::CodeRepoUpload { naddr } }
        }
        CodeChunkArgs::RepoNewFile { naddr } => {
            rsx! { nostrblue_code::routes::code::CodeRepoNewFile { naddr } }
        }
        CodeChunkArgs::RepoEditFile { naddr, git_ref, path } => {
            rsx! { nostrblue_code::routes::code::CodeRepoEditFile { naddr, git_ref, path } }
        }
        CodeChunkArgs::RepoArchitecture { naddr } => {
            rsx! { nostrblue_code::routes::code::CodeRepoArchitecture { naddr } }
        }
        CodeChunkArgs::RepoReleases { naddr } => {
            rsx! { nostrblue_code::routes::code::CodeRepoReleases { naddr } }
        }
        CodeChunkArgs::RepoDiscussions { naddr } => {
            rsx! { nostrblue_code::routes::code::CodeRepoDiscussions { naddr } }
        }
        CodeChunkArgs::DiscussionNew { naddr } => {
            rsx! { nostrblue_code::routes::code::CodeDiscussionNew { naddr } }
        }
        CodeChunkArgs::RepoTree { naddr, git_ref, path } => {
            rsx! { nostrblue_code::routes::code::CodeRepoTree { naddr, git_ref, path } }
        }
        CodeChunkArgs::RepoBlob { naddr, git_ref, path } => {
            rsx! { nostrblue_code::routes::code::CodeRepoBlob { naddr, git_ref, path } }
        }
        CodeChunkArgs::UserProfile { pubkey } => {
            rsx! { nostrblue_code::components::viewers::code_profile_viewer::CodeProfileViewer { pubkey } }
        }
        CodeChunkArgs::Pages => rsx! { nostrblue_code::routes::code::CodePages {} },
        CodeChunkArgs::RepoPages { naddr } => {
            rsx! { nostrblue_code::routes::code::CodeRepoPages { naddr } }
        }
        CodeChunkArgs::RepoViewer { naddr } => {
            rsx! { nostrblue_code::components::viewers::code_repo_viewer::CodeRepoViewer { naddr } }
        }
        CodeChunkArgs::IssueViewer { note_id } => {
            rsx! { nostrblue_code::components::viewers::code_issue_viewer::CodeIssueViewer { note_id } }
        }
        CodeChunkArgs::PullViewer { note_id } => {
            rsx! { nostrblue_code::components::viewers::code_pull_viewer::CodePullViewer { note_id } }
        }
        CodeChunkArgs::DiscussionViewer {
            note_id,
            prefetched_event,
        } => {
            if let Some(ev) = prefetched_event
                && let Some(disc) = nostrblue_code::utils::nip34::Discussion::from_event(&ev)
            {
                nostrblue_code::stores::code_store::cache_discussion(disc);
            }
            rsx! { nostrblue_code::components::viewers::code_discussion_viewer::CodeDiscussionViewer { note_id } }
        }
        CodeChunkArgs::SnippetViewer { note_id } => {
            rsx! { nostrblue_code::components::viewers::code_snippet_viewer::CodeSnippetViewer { note_id } }
        }
        CodeChunkArgs::CodeRepoCardFromEvent {
            event,
            fallback_naddr,
        } => {
            if let Some(repo) = nostrblue_code::utils::nip34::Repository::from_event(&event) {
                rsx! {
                    nostrblue_code::components::code::repo_card::CodeRepoCardCompact { repo }
                }
            } else if let Some(addr) = fallback_naddr {
                rsx! {
                    Link {
                        to: crate::routes::Route::AddressViewer { address: addr },
                        class: "inline-flex items-center gap-2 px-3 py-2 bg-blue-100 dark:bg-blue-900/30 text-blue-800 dark:text-blue-200 rounded-lg hover:bg-blue-200 dark:hover:bg-blue-800/40 transition text-sm",
                        "View Repository"
                    }
                }
            } else {
                rsx! {}
            }
        }
        CodeChunkArgs::CodeSnippetEmbedFromEvent { event } => {
            if let Some(snippet) = nostrblue_code::utils::nip34::DisplaySnippet::from_event(&event)
            {
                rsx! {
                    nostrblue_code::components::code::CodeSnippetEmbed { snippet }
                }
            } else {
                rsx! {}
            }
        }
    }
}

crate::define_vertical_loader!(
    pub static CODE_LOADER: CodeChunkArgs,
    module = "code",
    entry = render_code_chunk
);

#[component]
pub fn CodeHome() -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::Home, label: "Code".to_string() } }
}
#[component]
pub fn CodeNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::New, label: "New Repository".to_string() } }
}
#[component]
pub fn CodeStars() -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::Stars, label: "Starred Repositories".to_string() } }
}
#[component]
pub fn CodeBounties() -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::Bounties, label: "Code Bounties".to_string() } }
}
#[component]
pub fn CodeSettings() -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::Settings, label: "Code Settings".to_string() } }
}
#[component]
pub fn CodeGlobalIssues() -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::GlobalIssues, label: "Issues".to_string() } }
}
#[component]
pub fn CodeGlobalPulls() -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::GlobalPulls, label: "Pull Requests".to_string() } }
}
#[component]
pub fn CodeNotifications() -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::Notifications, label: "Code Notifications".to_string() } }
}
#[component]
pub fn CodeExplore() -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::Explore, label: "Explore Code".to_string() } }
}
#[component]
pub fn CodeRepositories() -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::Repositories, label: "Repositories".to_string() } }
}
#[component]
pub fn CodeSnippets() -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::Snippets, label: "Code Snippets".to_string() } }
}
#[component]
pub fn CodeSnippetNew() -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::SnippetNew, label: "New Snippet".to_string() } }
}
#[component]
pub fn CodeImport() -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::Import, label: "Import Repository".to_string() } }
}
#[component]
pub fn CodeSearch(q: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::Search { q }, label: "Code Search".to_string() } }
}
#[component]
pub fn CodeRepoCommits(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoCommits { naddr }, label: "Commits".to_string() } }
}
#[component]
pub fn CodeRepoCommit(naddr: String, sha: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoCommit { naddr, sha }, label: "Commit".to_string() } }
}
#[component]
pub fn CodeRepoIssues(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoIssues { naddr }, label: "Repository Issues".to_string() } }
}
#[component]
pub fn CodeIssueNew(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::IssueNew { naddr }, label: "New Issue".to_string() } }
}
#[component]
pub fn CodeRepoPulls(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoPulls { naddr }, label: "Pull Requests".to_string() } }
}
#[component]
pub fn CodePullNew(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::PullNew { naddr }, label: "New Pull Request".to_string() } }
}
#[component]
pub fn CodeRepoSettings(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoSettings { naddr }, label: "Repository Settings".to_string() } }
}
#[component]
pub fn CodeRepoInsights(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoInsights { naddr }, label: "Repository Insights".to_string() } }
}
#[component]
pub fn CodeRepoProjects(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoProjects { naddr }, label: "Repository Projects".to_string() } }
}
#[component]
pub fn CodeRepoBlame(naddr: String, git_ref: String, path: Vec<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoBlame { naddr, git_ref, path }, label: "Git Blame".to_string() } }
}
#[component]
pub fn CodeRepoCompare(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoCompare { naddr }, label: "Compare Branches".to_string() } }
}
#[component]
pub fn CodeRepoUpload(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoUpload { naddr }, label: "Upload Files".to_string() } }
}
#[component]
pub fn CodeRepoNewFile(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoNewFile { naddr }, label: "New File".to_string() } }
}
#[component]
pub fn CodeRepoEditFile(naddr: String, git_ref: String, path: Vec<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoEditFile { naddr, git_ref, path }, label: "Edit File".to_string() } }
}
#[component]
pub fn CodeRepoArchitecture(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoArchitecture { naddr }, label: "Architecture".to_string() } }
}
#[component]
pub fn CodeRepoReleases(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoReleases { naddr }, label: "Releases".to_string() } }
}
#[component]
pub fn CodeRepoDiscussions(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoDiscussions { naddr }, label: "Discussions".to_string() } }
}
#[component]
pub fn CodeDiscussionNew(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::DiscussionNew { naddr }, label: "New Discussion".to_string() } }
}
#[component]
pub fn CodeRepoTree(naddr: String, git_ref: String, path: Vec<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoTree { naddr, git_ref, path }, label: "Repository Files".to_string() } }
}
#[component]
pub fn CodeRepoBlob(naddr: String, git_ref: String, path: Vec<String>) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoBlob { naddr, git_ref, path }, label: "File Viewer".to_string() } }
}
#[component]
pub fn CodeUserProfile(pubkey: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::UserProfile { pubkey }, label: "Developer Profile".to_string() } }
}
#[component]
pub fn CodePages() -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::Pages, label: "Code Pages".to_string() } }
}
#[component]
pub fn CodeRepoPages(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoPages { naddr }, label: "Repository Pages".to_string() } }
}
#[component]
pub fn CodeRepoViewerLazy(naddr: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::RepoViewer { naddr }, label: "Repository".to_string() } }
}
#[component]
pub fn CodeIssueViewerLazy(note_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::IssueViewer { note_id }, label: "Issue".to_string() } }
}
#[component]
pub fn CodePullViewerLazy(note_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::PullViewer { note_id }, label: "Pull Request".to_string() } }
}
#[component]
pub fn CodeDiscussionViewerLazy(
    note_id: String,
    #[props(default)] prefetched_event: Option<Box<NostrEvent>>,
) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::DiscussionViewer { note_id, prefetched_event }, label: "Discussion".to_string() } }
}
#[component]
pub fn CodeSnippetViewerLazy(note_id: String) -> Element {
    rsx! { LazyVerticalBoundary { loader: CODE_LOADER, args: CodeChunkArgs::SnippetViewer { note_id }, label: "Code Snippet".to_string() } }
}
#[component]
pub fn CodeRepoCardCompactLazy(
    event: Box<NostrEvent>,
    #[props(default)] fallback_naddr: Option<String>,
) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: CODE_LOADER,
            args: CodeChunkArgs::CodeRepoCardFromEvent { event, fallback_naddr },
            label: "Repository".to_string(),
            compact: true,
        }
    }
}
#[component]
pub fn CodeSnippetEmbedLazy(event: Box<NostrEvent>) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: CODE_LOADER,
            args: CodeChunkArgs::CodeSnippetEmbedFromEvent { event },
            label: "Code Snippet".to_string(),
            compact: true,
        }
    }
}
