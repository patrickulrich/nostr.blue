//! Code Import Page
//!
//! Import repositories from GitHub, GitLab, or Codeberg into NIP-34 (Kind 30617)
//! using `ComposerShell` + `NostrPublishOptionsBar`.
use crate::components::composer::{
    ComposerCard, ComposerField, ComposerShell, ComposerWidth, NostrOptionsCaps, NostrOptionsState,
    NostrPublishOptionsBar,
};
use crate::components::{icons, ApiAuthRequiredState};
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::services::git_hosting::{
    github_import::{fetch_repo_from_url, GitHubRepo},
    publish_repository_with_extras,
};
use crate::stores::auth_store;
use dioxus::prelude::*;
use nostr_sdk::prelude::Tag;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImportStep {
    EnterUrl,
    Preview,
    Configure,
    Publishing,
    Complete,
}

#[component]
pub fn CodeImport() -> Element {
    let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
    let mut current_step = use_signal(|| ImportStep::EnterUrl);
    let mut url_input = use_signal(String::new);
    let mut is_fetching = use_signal(|| false);
    let mut error_message = use_signal(|| None::<String>);
    let mut imported_repo = use_signal(|| None::<GitHubRepo>);
    let mut repo_id = use_signal(String::new);
    let mut repo_name = use_signal(String::new);
    let mut repo_description = use_signal(String::new);
    let mut include_web_url = use_signal(|| true);
    let mut include_clone_url = use_signal(|| true);
    let mut published_naddr = use_signal(|| None::<String>);
    let nostr_opts = use_signal(NostrOptionsState::default);

    let content_hash = use_memo(move || {
        calculate_multi_hash(&[
            &url_input.read(),
            &repo_id.read(),
            &repo_name.read(),
            &repo_description.read(),
            if *include_web_url.read() { "1" } else { "0" },
            if *include_clone_url.read() { "1" } else { "0" },
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    if !is_authenticated {
        return rsx! {
            ApiAuthRequiredState {
                description: Some("Connect with your Nostr identity to import repositories.".to_string()),
                back_to: Some(crate::route_paths::code_home().into()),
                back_label: "Back to Code".to_string(),
            }
        };
    }

    let handle_fetch_repo = use_callback(move |_: ()| {
        let url = url_input.read().trim().to_string();
        if url.is_empty() {
            error_message.set(Some("Please enter a repository URL".to_string()));
            return;
        }
        spawn(async move {
            is_fetching.set(true);
            error_message.set(None);
            match fetch_repo_from_url(&url).await {
                Ok(repo) => {
                    let slug = repo
                        .name
                        .to_lowercase()
                        .chars()
                        .map(|c| {
                            if c.is_ascii_alphanumeric() || c == '-' {
                                c
                            } else {
                                '-'
                            }
                        })
                        .collect::<String>()
                        .trim_matches('-')
                        .to_string();
                    repo_id.set(if slug.is_empty() {
                        repo.name.clone()
                    } else {
                        slug
                    });
                    repo_name.set(repo.name.clone());
                    repo_description.set(repo.description.clone().unwrap_or_default());
                    imported_repo.set(Some(repo));
                    current_step.set(ImportStep::Preview);
                }
                Err(e) => {
                    error_message.set(Some(e));
                }
            }
            is_fetching.set(false);
        });
    });

    let handle_publish = use_callback(move |_: ()| {
        let repo = match imported_repo.read().clone() {
            Some(r) => r,
            None => return,
        };
        let id = repo_id.read().trim().to_string();
        if id.is_empty() {
            error_message.set(Some("Repository ID is required".to_string()));
            return;
        }
        let name = repo_name.read().clone();
        let description = repo_description.read().clone();
        let include_web = *include_web_url.read();
        let include_clone = *include_clone_url.read();
        let opts_tags = nostr_opts.read().to_publish_options().to_nostr_tags();

        spawn(async move {
            current_step.set(ImportStep::Publishing);
            error_message.set(None);
            let mut clone_urls = vec![];
            let mut web_urls = vec![];
            if include_clone {
                clone_urls.push(repo.clone_url.as_str());
            }
            if include_web {
                web_urls.push(repo.html_url.as_str());
            }
            let mut relays: Vec<String> = crate::utils::relay::configured_write_relay_urls()
                .into_iter()
                .map(|r| r.to_string())
                .collect();
            for default_r in crate::stores::relay::specialty::urls::CODE_DISCOVERY {
                if !relays.iter().any(|r| r == default_r) {
                    relays.push((*default_r).to_string());
                }
            }
            let relay_refs: Vec<&str> = relays.iter().map(String::as_str).collect();
            let name_opt = (!name.trim().is_empty()).then_some(name.trim());
            let desc_opt = (!description.trim().is_empty()).then_some(description.trim());
            let mut extra_tags: Vec<Tag> = repo
                .topics
                .iter()
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| !t.is_empty())
                .map(Tag::hashtag)
                .collect();
            extra_tags.extend(opts_tags);

            match publish_repository_with_extras(
                &id,
                name_opt,
                desc_opt,
                &clone_urls,
                &web_urls,
                &relay_refs,
                &[],
                &extra_tags,
            )
            .await
            {
                Ok(event_id) => {
                    unsaved.mark_saved(*content_hash.read());
                    let addr = crate::stores::nostr_client::get_cached_pubkey()
                        .ok()
                        .and_then(|pk| {
                            use nostr_sdk::prelude::{Coordinate, Kind, ToBech32};
                            Coordinate::new(Kind::GitRepoAnnouncement, pk)
                                .identifier(&id)
                                .to_bech32()
                                .ok()
                        })
                        .unwrap_or_else(|| event_id.to_hex());
                    published_naddr.set(Some(addr));
                    current_step.set(ImportStep::Complete);
                }
                Err(e) => {
                    error_message.set(Some(e));
                    current_step.set(ImportStep::Configure);
                }
            }
        });
    });

    let step = *current_step.read();
    let (submit_label, submitting_label, can_submit, is_submitting) = match step {
        ImportStep::EnterUrl => (
            "Fetch Repo".to_string(),
            "Fetching…".to_string(),
            !url_input.read().trim().is_empty() && !*is_fetching.read(),
            *is_fetching.read(),
        ),
        ImportStep::Preview => (
            "Continue".to_string(),
            "Loading…".to_string(),
            imported_repo.read().is_some(),
            false,
        ),
        ImportStep::Configure => (
            "Publish to Nostr".to_string(),
            "Publishing…".to_string(),
            !repo_id.read().trim().is_empty(),
            false,
        ),
        ImportStep::Publishing => (
            "Publishing…".to_string(),
            "Publishing…".to_string(),
            false,
            true,
        ),
        ImportStep::Complete => (
            "Imported".to_string(),
            "Imported".to_string(),
            false,
            false,
        ),
    };

    let on_shell_submit = move |_: ()| {
        let cur = *current_step.peek();
        match cur {
            ImportStep::EnterUrl => handle_fetch_repo.call(()),
            ImportStep::Preview => current_step.set(ImportStep::Configure),
            ImportStep::Configure => handle_publish.call(()),
            ImportStep::Publishing | ImportStep::Complete => {}
        }
    };

    let preview_tags = {
        let mut tags = Vec::new();
        let id = repo_id.read().trim().to_string();
        if !id.is_empty() {
            tags.push(vec!["d".to_string(), id]);
        }
        if let Some(ref r) = *imported_repo.read() {
            if *include_clone_url.read() {
                tags.push(vec!["clone".to_string(), r.clone_url.clone()]);
            }
            if *include_web_url.read() {
                tags.push(vec!["web".to_string(), r.html_url.clone()]);
            }
        }
        tags
    };

    rsx! {
        ComposerShell {
            action_icon: Some(rsx! { crate::components::icons::CodeBracketIcon { class: "w-4 h-4".to_string() } }),
            auth_icon: Some(rsx! { crate::components::icons::CodeBracketIcon { class: "w-7 h-7".to_string() } }),
            action_accent: Some("text-slate-600 dark:text-slate-300"),
            title: "Import Repository".to_string(),
            subtitle: Some("GitHub, GitLab, or Codeberg → NIP-34 Kind 30617".to_string()),
            width: ComposerWidth::Standard,
            back_route: Some(crate::route_paths::code_home().into()),
            submit_label,
            submitting_label,
            can_submit,
            is_submitting,
            on_submit: on_shell_submit,
            error: error_message.read().clone(),
            on_dismiss_error: move |_| error_message.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read() && step != ImportStep::Complete,

            div { class: "pb-2",
                StepIndicator { current: step }
            }

            match step {
                ImportStep::EnterUrl => rsx! {
                    EnterUrlStep {
                        url_input,
                        is_fetching: *is_fetching.read(),
                        on_submit: move |_| handle_fetch_repo.call(()),
                    }
                },
                ImportStep::Preview => rsx! {
                    PreviewStep {
                        repo: imported_repo.read().clone(),
                        on_continue: move |_| current_step.set(ImportStep::Configure),
                        on_back: move |_| current_step.set(ImportStep::EnterUrl),
                    }
                },
                ImportStep::Configure => rsx! {
                    ConfigureStep {
                        repo_id,
                        repo_name,
                        repo_description,
                        include_web_url,
                        include_clone_url,
                        on_publish: move |_| handle_publish.call(()),
                        on_back: move |_| current_step.set(ImportStep::Preview),
                    }
                    NostrPublishOptionsBar {
                        state: nostr_opts,
                        caps: NostrOptionsCaps::CODE,
                        event_kind: 30617,
                        preview_tags,
                        disabled: false,
                    }
                },
                ImportStep::Publishing => rsx! {
                    PublishingStep {}
                },
                ImportStep::Complete => rsx! {
                    CompleteStep {
                        repo_name: repo_name.read().clone(),
                        published_addr: published_naddr.read().clone(),
                        on_reset: move |_| {
                            url_input.set(String::new());
                            imported_repo.set(None);
                            repo_id.set(String::new());
                            repo_name.set(String::new());
                            repo_description.set(String::new());
                            include_web_url.set(true);
                            include_clone_url.set(true);
                            published_naddr.set(None);
                            error_message.set(None);
                            current_step.set(ImportStep::EnterUrl);
                        },
                    }
                },
            }
        }
    }
}

#[component]
fn StepIndicator(current: ImportStep) -> Element {
    let steps = ["URL", "Preview", "Configure", "Publish"];
    let current_idx = match current {
        ImportStep::EnterUrl => 0,
        ImportStep::Preview => 1,
        ImportStep::Configure => 2,
        ImportStep::Publishing | ImportStep::Complete => 3,
    };
    rsx! {
        div { class: "flex items-center justify-center gap-2",
            for (idx, label) in steps.iter().enumerate() {
                div { key: "{label}", class: "flex items-center gap-2",
                    if idx > 0 {
                        div { class: if idx <= current_idx { "w-8 h-0.5 bg-primary" } else { "w-8 h-0.5 bg-muted" } }
                    }
                    div { class: "flex items-center gap-1.5",
                        div {
                            class: if idx < current_idx {
                                "w-6 h-6 rounded-full bg-primary text-primary-foreground flex items-center justify-center text-xs"
                            } else if idx == current_idx {
                                "w-6 h-6 rounded-full bg-primary text-primary-foreground flex items-center justify-center text-xs ring-2 ring-primary ring-offset-2 ring-offset-background"
                            } else {
                                "w-6 h-6 rounded-full bg-muted text-muted-foreground flex items-center justify-center text-xs"
                            },
                            if idx < current_idx {
                                icons::CheckIcon { class: "w-3.5 h-3.5".to_string() }
                            } else {
                                "{idx + 1}"
                            }
                        }
                        span { class: if idx <= current_idx { "text-xs font-medium" } else { "text-xs text-muted-foreground" },
                            "{label}"
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn EnterUrlStep(
    url_input: Signal<String>,
    is_fetching: bool,
    on_submit: EventHandler<()>,
) -> Element {
    let handle_key_press = move |e: KeyboardEvent| {
        if e.key() == Key::Enter && !is_fetching {
            on_submit.call(());
        }
    };
    rsx! {
        ComposerCard {
            title: Some("Import Existing Repository".to_string()),
            description: Some("Link an existing GitHub, GitLab, or Codeberg repository to Nostr by publishing a NIP-34 Kind 30617 announcement.".to_string()),

            ComposerField {
                label: "Repository URL".to_string(),
                required: true,
                helper: Some("Accepts HTTPS, SSH (git@...), or bare host/owner/repo URLs.".to_string()),
                input {
                    class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                    r#type: "text",
                    placeholder: "https://github.com/owner/repo or https://gitlab.com/group/repo",
                    value: "{url_input}",
                    disabled: is_fetching,
                    oninput: move |e| url_input.set(e.value()),
                    onkeypress: handle_key_press,
                }
            }

            div { class: "flex items-center justify-between flex-wrap gap-3 pt-1",
                div { class: "flex items-center gap-2 flex-wrap",
                    PlatformBadge { name: "GitHub" }
                    PlatformBadge { name: "GitLab" }
                    PlatformBadge { name: "Codeberg" }
                }
                button {
                    r#type: "button",
                    class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl text-sm font-semibold hover:bg-primary/90 transition disabled:opacity-50 inline-flex items-center gap-2 cursor-pointer",
                    disabled: is_fetching || url_input.read().trim().is_empty(),
                    onclick: move |_| on_submit.call(()),
                    if is_fetching {
                        icons::SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                        "Fetching…"
                    } else {
                        icons::DownloadIcon { class: "w-4 h-4".to_string() }
                        "Fetch Repository"
                    }
                }
            }
        }
    }
}

#[component]
fn PlatformBadge(name: &'static str) -> Element {
    rsx! {
        span { class: "inline-flex items-center gap-1 px-2.5 py-1 bg-primary/10 text-primary rounded-full text-xs font-medium",
            icons::CheckIcon { class: "w-3 h-3".to_string() }
            "{name}"
        }
    }
}

#[component]
fn PreviewStep(
    repo: Option<GitHubRepo>,
    on_continue: EventHandler<MouseEvent>,
    on_back: EventHandler<MouseEvent>,
) -> Element {
    let repo = match repo {
        Some(r) => r,
        None => {
            return rsx! {
                ComposerCard {
                    p { class: "text-sm text-muted-foreground", "No repository metadata loaded." }
                }
            };
        }
    };
    rsx! {
        ComposerCard {
            title: Some("Repository Preview".to_string()),

            div { class: "flex items-start gap-4",
                if !repo.owner.avatar_url.is_empty() && crate::utils::validation::safe_external_href(&repo.owner.avatar_url).is_some() {
                    img {
                        class: "w-12 h-12 rounded-xl object-cover bg-muted shrink-0",
                        src: "{repo.owner.avatar_url}",
                        alt: "{repo.owner.login}",
                        referrerpolicy: "no-referrer",
                    }
                } else {
                    div { class: "w-12 h-12 rounded-xl bg-primary/10 text-primary flex items-center justify-center shrink-0",
                        icons::BookClosedIcon { class: "w-6 h-6".to_string() }
                    }
                }
                div { class: "flex-1 min-w-0",
                    h2 { class: "font-semibold text-base text-foreground truncate", "{repo.full_name}" }
                    if let Some(desc) = &repo.description {
                        p { class: "text-sm text-muted-foreground mt-1", "{desc}" }
                    }
                }
            }

            div { class: "flex flex-wrap gap-4 text-xs sm:text-sm text-muted-foreground",
                if let Some(lang) = &repo.language {
                    span { class: "inline-flex items-center gap-1.5 text-foreground font-medium",
                        span { class: "w-2.5 h-2.5 rounded-full bg-primary" }
                        "{lang}"
                    }
                }
                span { class: "inline-flex items-center gap-1 tabular-nums",
                    icons::StarIcon { class: "w-3.5 h-3.5".to_string() }
                    "{repo.stargazers_count}"
                }
                span { class: "inline-flex items-center gap-1 tabular-nums",
                    icons::GitBranchIcon { class: "w-3.5 h-3.5".to_string() }
                    "{repo.forks_count} forks"
                }
                span { class: "inline-flex items-center gap-1 tabular-nums",
                    icons::InfoCircleIcon { class: "w-3.5 h-3.5".to_string() }
                    "{repo.open_issues_count} issues"
                }
            }

            div { class: "space-y-2 text-xs",
                div { class: "flex items-center gap-2 p-2.5 bg-muted/60 rounded-xl",
                    span { class: "text-muted-foreground shrink-0 font-medium", "Clone:" }
                    code { class: "truncate font-mono text-foreground", "{repo.clone_url}" }
                }
                div { class: "flex items-center gap-2 p-2.5 bg-muted/60 rounded-xl",
                    span { class: "text-muted-foreground shrink-0 font-medium", "Web:" }
                    code { class: "truncate font-mono text-foreground", "{repo.html_url}" }
                }
            }

            if !repo.topics.is_empty() {
                div { class: "flex flex-wrap gap-1.5",
                    for topic in repo.topics.iter() {
                        span {
                            key: "{topic}",
                            class: "px-2.5 py-0.5 bg-primary/10 text-primary rounded-full text-xs font-medium",
                            "#{topic}"
                        }
                    }
                }
            }

            div { class: "flex gap-3 pt-2",
                button {
                    r#type: "button",
                    class: "flex-1 py-2.5 border border-border rounded-xl text-sm font-medium hover:bg-accent transition cursor-pointer",
                    onclick: move |e| on_back.call(e),
                    "Back"
                }
                button {
                    r#type: "button",
                    class: "flex-1 py-2.5 bg-primary text-primary-foreground rounded-xl text-sm font-semibold hover:bg-primary/90 transition cursor-pointer",
                    onclick: move |e| on_continue.call(e),
                    "Continue"
                }
            }
        }
    }
}

#[component]
fn ConfigureStep(
    repo_id: Signal<String>,
    repo_name: Signal<String>,
    repo_description: Signal<String>,
    include_web_url: Signal<bool>,
    include_clone_url: Signal<bool>,
    on_publish: EventHandler<MouseEvent>,
    on_back: EventHandler<MouseEvent>,
) -> Element {
    rsx! {
        ComposerCard {
            title: Some("Configure NIP-34 Announcement".to_string()),
            description: Some("Your Git history remains hosted on the source forge; this Kind 30617 event registers it on Nostr for decentralized issues, PRs, and discovery.".to_string()),

            ComposerField {
                label: "Repository ID".to_string(),
                required: true,
                helper: Some("Unique kebab-case d-tag identifier.".to_string()),
                input {
                    class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                    r#type: "text",
                    placeholder: "my-project",
                    value: "{repo_id}",
                    oninput: move |e| repo_id.set(e.value()),
                }
            }
            ComposerField { label: "Display Name".to_string(),
                input {
                    class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                    r#type: "text",
                    placeholder: "My Project",
                    value: "{repo_name}",
                    oninput: move |e| repo_name.set(e.value()),
                }
            }
            ComposerField { label: "Description".to_string(),
                textarea {
                    class: "w-full h-24 px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50 resize-y",
                    placeholder: "A brief description of your project...",
                    value: "{repo_description}",
                    oninput: move |e| repo_description.set(e.value()),
                }
            }
            div { class: "space-y-2.5",
                label { class: "block text-sm font-medium", "Include URLs" }
                label { class: "flex items-center gap-3 p-3 bg-muted/60 rounded-xl cursor-pointer",
                    input {
                        r#type: "checkbox",
                        class: "w-4 h-4 rounded border-border accent-primary",
                        checked: *include_clone_url.read(),
                        onchange: move |e| include_clone_url.set(e.checked()),
                    }
                    div {
                        div { class: "font-medium text-sm", "Clone URL" }
                        div { class: "text-xs text-muted-foreground", "Allow cloning and in-browser git browsing via HTTPS" }
                    }
                }
                label { class: "flex items-center gap-3 p-3 bg-muted/60 rounded-xl cursor-pointer",
                    input {
                        r#type: "checkbox",
                        class: "w-4 h-4 rounded border-border accent-primary",
                        checked: *include_web_url.read(),
                        onchange: move |e| include_web_url.set(e.checked()),
                    }
                    div {
                        div { class: "font-medium text-sm", "Web URL" }
                        div { class: "text-xs text-muted-foreground", "Link to upstream web interface" }
                    }
                }
            }
            div { class: "flex gap-3 pt-2",
                button {
                    r#type: "button",
                    class: "flex-1 py-2.5 border border-border rounded-xl text-sm font-medium hover:bg-accent transition cursor-pointer",
                    onclick: move |e| on_back.call(e),
                    "Back"
                }
                button {
                    r#type: "button",
                    class: "flex-1 py-2.5 bg-primary text-primary-foreground rounded-xl text-sm font-semibold hover:bg-primary/90 transition cursor-pointer",
                    onclick: move |e| on_publish.call(e),
                    "Publish to Nostr"
                }
            }
        }
    }
}

#[component]
fn PublishingStep() -> Element {
    rsx! {
        ComposerCard {
            div { class: "text-center py-10 space-y-4",
                div { class: "w-14 h-14 mx-auto rounded-full bg-primary/10 flex items-center justify-center",
                    icons::SpinnerIcon { class: "w-7 h-7 text-primary animate-spin".to_string() }
                }
                h3 { class: "font-semibold text-lg", "Publishing…" }
                p { class: "text-sm text-muted-foreground", "Creating your NIP-34 repository announcement on Nostr" }
            }
        }
    }
}

#[component]
fn CompleteStep(
    repo_name: String,
    published_addr: Option<String>,
    on_reset: EventHandler<()>,
) -> Element {
    rsx! {
        ComposerCard {
            div { class: "text-center py-8 space-y-5",
                div { class: "w-14 h-14 mx-auto rounded-full bg-emerald-500/10 flex items-center justify-center",
                    icons::CheckCircleIcon { class: "w-7 h-7 text-emerald-500".to_string() }
                }
                div {
                    h3 { class: "font-semibold text-lg", "Repository Published!" }
                    p { class: "text-sm text-muted-foreground mt-1", "\"{repo_name}\" has been announced on Nostr." }
                }
                if let Some(ref addr) = published_addr {
                    div { class: "p-3 bg-muted/60 rounded-xl text-left",
                        p { class: "text-xs text-muted-foreground mb-1",
                            if addr.starts_with("naddr1") { "Repository Address" } else { "Event ID" }
                        }
                        code { class: "text-xs font-mono break-all", "{addr}" }
                    }
                }
                div { class: "flex flex-col gap-2.5",
                    if let Some(ref addr) = published_addr {
                        if addr.starts_with("naddr1") {
                            Link {
                                to: crate::route_paths::address(&(addr.clone())),
                                class: "py-2.5 bg-primary text-primary-foreground rounded-xl text-sm font-semibold hover:bg-primary/90 transition text-center",
                                "Open Repository"
                            }
                        }
                    }
                    Link {
                        to: crate::route_paths::code_repositories(),
                        class: "py-2.5 border border-border rounded-xl text-sm font-medium hover:bg-accent transition text-center",
                        "View My Repositories"
                    }
                    button {
                        r#type: "button",
                        class: "py-2.5 border border-border rounded-xl text-sm font-medium hover:bg-accent transition cursor-pointer",
                        onclick: move |_| on_reset.call(()),
                        "Import Another"
                    }
                }
            }
        }
    }
}
