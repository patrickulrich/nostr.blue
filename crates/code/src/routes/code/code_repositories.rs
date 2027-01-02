//! My Repositories Page
//!
//! Lists the signed-in user's NIP-34 repositories inside `CodeHubShell`.
use crate::components::code::{CodeHubShell, CodeHubTab};
use crate::components::{icons, ApiAuthRequiredState, CodeRepoCard};
use crate::hooks::{use_nostr_resource, NostrResourceState};
use crate::services::git_hosting::fetch_user_repositories;
use crate::stores::auth_store;
use dioxus::prelude::*;
use nostr::key::PublicKey;

#[component]
pub fn CodeRepositories() -> Element {
    let auth = auth_store::AUTH_STATE.read();

    let repos = use_nostr_resource(move || {
        let pk = auth_store::AUTH_STATE
            .read()
            .pubkey
            .clone()
            .unwrap_or_default();
        async move {
            if pk.is_empty() {
                return Err("No public key".to_string());
            }
            let pubkey = PublicKey::parse(&pk).map_err(|_| "Invalid public key")?;
            fetch_user_repositories(&pubkey, 50)
                .await
                .map_err(|e| e.to_string())
        }
    });

    if !auth.is_authenticated {
        return rsx! {
            CodeHubShell { active_tab: CodeHubTab::Repositories,
                ApiAuthRequiredState {
                    description: Some("Connect with your Nostr identity to view and manage your repositories.".to_string()),
                    back_to: Some(crate::route_paths::code_home().into()),
                    back_label: "Back to Code".to_string(),
                }
            }
        };
    }

    rsx! {
        CodeHubShell {
            active_tab: CodeHubTab::Repositories,
            trailing: Some(rsx! {
                Link {
                    to: crate::route_paths::code_import(),
                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 text-xs font-medium rounded-full border border-border bg-card hover:bg-accent transition",
                    icons::DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                    span { class: "hidden sm:inline", "Import" }
                }
            }),
            div { class: "space-y-4",
                div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4 flex items-start gap-3",
                    div { class: "w-9 h-9 rounded-xl bg-primary/10 text-primary flex items-center justify-center shrink-0",
                        icons::GitBranchIcon { class: "w-4.5 h-4.5".to_string() }
                    }
                    div {
                        h2 { class: "text-sm font-semibold text-foreground", "My NIP-34 Repositories" }
                        p { class: "text-xs text-muted-foreground mt-0.5",
                            "Manage issues, pull requests, releases, and static pages without centralized servers."
                        }
                    }
                }
                match &*repos.state().read() {
                    NostrResourceState::Loaded(list) if !list.is_empty() => rsx! {
                        div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
                            for repo in list.iter() {
                                CodeRepoCard { key: "{repo.event_id}", repo: repo.clone() }
                            }
                        }
                    },
                    NostrResourceState::Loaded(_) => rsx! { EmptyState {} },
                    NostrResourceState::Error(e) => rsx! {
                        div { class: "nb-orb-surface rounded-2xl border border-destructive/30 p-8 text-center space-y-2",
                            p { class: "text-sm text-destructive", "Error loading repositories: {e}" }
                        }
                    },
                    _ => rsx! { LoadingState {} },
                }
            }
        }
    }
}

#[component]
fn EmptyState() -> Element {
    rsx! {
        div { class: "nb-orb-surface rounded-2xl border border-border/60 p-10 text-center space-y-4",
            div { class: "w-16 h-16 mx-auto rounded-full bg-muted flex items-center justify-center",
                icons::BookClosedIcon { class: "w-8 h-8 text-muted-foreground".to_string() }
            }
            h3 { class: "font-semibold text-lg text-foreground", "No Repositories Yet" }
            p { class: "text-sm text-muted-foreground max-w-md mx-auto",
                "Import a Git repository from GitHub, GitLab, or Codeberg, or create a new repository announcement."
            }
            div { class: "flex flex-wrap items-center justify-center gap-3 pt-1",
                Link {
                    to: crate::route_paths::code_import(),
                    class: "inline-flex items-center gap-2 px-5 py-2.5 bg-primary text-primary-foreground rounded-xl hover:bg-primary/90 transition text-sm font-medium",
                    icons::DownloadIcon { class: "w-4 h-4".to_string() }
                    "Import Repository"
                }
                Link {
                    to: crate::route_paths::code_new(),
                    class: "inline-flex items-center gap-2 px-5 py-2.5 border border-border rounded-xl hover:bg-accent transition text-sm font-medium",
                    icons::PlusIcon { class: "w-4 h-4".to_string() }
                    "Create Repository"
                }
            }
        }
    }
}

#[component]
fn LoadingState() -> Element {
    rsx! {
        div { class: "grid grid-cols-1 md:grid-cols-2 gap-3",
            for i in 0..4 {
                div {
                    key: "{i}",
                    class: "p-4 rounded-2xl bg-card border border-border/60 animate-pulse space-y-3",
                    div { class: "flex items-start gap-3",
                        div { class: "w-10 h-10 rounded-xl bg-muted" }
                        div { class: "flex-1 space-y-2",
                            div { class: "h-4 bg-muted rounded w-1/3" }
                            div { class: "h-3 bg-muted rounded w-1/4" }
                        }
                    }
                    div { class: "h-3 bg-muted rounded w-2/3" }
                }
            }
        }
    }
}
